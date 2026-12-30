//! Handshake, bounded input framing, heartbeat handling and response delivery.

use super::{
    Client, ClientError, ClientIdentity, DEFAULT_HANDSHAKE_TIMEOUT, EventView, RequestError, Shared,
};
use cob_server_protocol::{
    ClientMessage, ErrorCode, MAX_FRAME_BYTES, PROTOCOL_VERSION, ProtocolError, ServerMessage,
    decode,
};
use serde_json::Value;
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;

/// Convenience view of the parsed `welcome` message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WelcomeView {
    pub protocol_version: u32,
    pub server_version: String,
    pub platform: cob_server_protocol::PlatformInfo,
    pub capabilities: Vec<String>,
    pub heartbeat_interval_ms: u64,
}

impl Client {
    /// Connect over any bidirectional stream and complete the handshake.
    pub async fn connect<S>(
        stream: S,
        identity: ClientIdentity,
    ) -> Result<(Self, WelcomeView), ClientError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (read_half, write_half) = tokio::io::split(stream);
        let shared = Arc::new(Shared {
            writer: Mutex::new(Box::new(write_half)),
            pending: Mutex::new(HashMap::new()),
            pings: Mutex::new(HashMap::new()),
            events: Mutex::new(Vec::new()),
        });
        let closed = Arc::new(AtomicBool::new(false));
        let (welcome_tx, welcome_rx) = oneshot::channel();
        let reader_task = spawn_reader(read_half, shared.clone(), closed.clone(), Some(welcome_tx));

        let hello = ClientMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_version: identity.client_version,
            capabilities: identity.capabilities,
        };
        if let Err(error) = shared.send(&hello).await {
            reader_task.abort();
            return Err(error);
        }

        let welcome = match tokio::time::timeout(DEFAULT_HANDSHAKE_TIMEOUT, welcome_rx).await {
            Ok(Ok(Ok(welcome))) => welcome,
            Ok(Ok(Err(error))) => {
                reader_task.abort();
                return Err(error);
            }
            Ok(Err(_)) => {
                reader_task.abort();
                return Err(ClientError::Closed);
            }
            Err(_) => {
                reader_task.abort();
                return Err(ClientError::Timeout);
            }
        };

        let view = welcome.clone();
        Ok((
            Self {
                local: false,
                shared,
                service: Default::default(),
                next_id: AtomicU64::new(1),
                closed,
                welcome,
                reader_task: Some(reader_task),
            },
            view,
        ))
    }
}

fn spawn_reader<R>(
    reader: R,
    shared: Arc<Shared>,
    closed: Arc<AtomicBool>,
    mut welcome_tx: Option<oneshot::Sender<Result<WelcomeView, ClientError>>>,
) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut reader = BufReader::new(reader);
        let mut handshaked = false;
        let mut parts = HashMap::<u64, String>::new();
        loop {
            let frame = match read_frame_async(&mut reader).await {
                Ok(Some(frame)) => frame,
                Ok(None) => {
                    closed.store(true, Ordering::SeqCst);
                    if let Some(tx) = welcome_tx.take() {
                        let _ = tx.send(Err(ClientError::Closed));
                    }
                    shared.fail_pending(RequestError::Closed).await;
                    break;
                }
                Err(AsyncFrameError::Io(error)) => {
                    closed.store(true, Ordering::SeqCst);
                    if let Some(tx) = welcome_tx.take() {
                        let _ = tx.send(Err(ClientError::Io(error)));
                    }
                    shared.fail_pending(RequestError::Closed).await;
                    break;
                }
                Err(AsyncFrameError::TooLarge) => {
                    closed.store(true, Ordering::SeqCst);
                    let error = ProtocolError::new(
                        ErrorCode::FrameTooLarge,
                        format!("server frame exceeds {MAX_FRAME_BYTES} bytes"),
                    );
                    if let Some(tx) = welcome_tx.take() {
                        let _ = tx.send(Err(ClientError::Protocol(error.clone())));
                    }
                    shared.fail_pending(RequestError::Protocol(error)).await;
                    break;
                }
            };
            let message = match decode::<ServerMessage>(&frame) {
                Ok(message) => message,
                Err(error) => {
                    closed.store(true, Ordering::SeqCst);
                    if let Some(tx) = welcome_tx.take() {
                        let _ = tx.send(Err(ClientError::Protocol(error.clone())));
                    }
                    shared.fail_pending(RequestError::Protocol(error)).await;
                    break;
                }
            };
            match message {
                ServerMessage::Welcome {
                    protocol_version,
                    server_version,
                    platform,
                    capabilities,
                    heartbeat_interval_ms,
                } => {
                    if let Some(tx) = welcome_tx.take() {
                        if protocol_version != PROTOCOL_VERSION {
                            let error = ProtocolError::new(
                                ErrorCode::UnsupportedProtocol,
                                format!(
                                    "server protocol {protocol_version} does not match client protocol {PROTOCOL_VERSION}"
                                ),
                            );
                            let _ = tx.send(Err(ClientError::Protocol(error)));
                            closed.store(true, Ordering::SeqCst);
                            break;
                        }
                        let _ = tx.send(Ok(WelcomeView {
                            protocol_version,
                            server_version,
                            platform,
                            capabilities,
                            heartbeat_interval_ms,
                        }));
                        handshaked = true;
                    } else {
                        // A second welcome is a server protocol violation.
                        closed.store(true, Ordering::SeqCst);
                        shared.fail_pending(RequestError::Closed).await;
                        break;
                    }
                }
                ServerMessage::Response {
                    id,
                    mut result,
                    mut error,
                } => {
                    if error.is_none()
                        && let Some(value) = &result
                        && let Some(part) = value.get("_cob_git_part").and_then(Value::as_str)
                    {
                        if !shared.pending.lock().await.contains_key(&id) {
                            parts.remove(&id);
                            continue;
                        }
                        parts.entry(id).or_default().push_str(part);
                        if value.get("last").and_then(Value::as_bool) == Some(false) {
                            continue;
                        }
                        match serde_json::from_str(&parts.remove(&id).unwrap()) {
                            Ok(value) => result = Some(value),
                            Err(e) => {
                                result = None;
                                error = Some(ProtocolError::new(
                                    ErrorCode::MalformedFrame,
                                    e.to_string(),
                                ));
                            }
                        }
                    }
                    parts.remove(&id);
                    let sender = shared.pending.lock().await.remove(&id);
                    if let Some(sender) = sender {
                        let outcome = match (result, error) {
                            (Some(value), None) => Ok(value),
                            (None, Some(error)) => Err(RequestError::Protocol(error)),
                            _ => Err(RequestError::Protocol(ProtocolError::new(
                                ErrorCode::Internal,
                                "response must carry exactly one of result or error",
                            ))),
                        };
                        let _ = sender.send(outcome);
                    }
                }
                ServerMessage::Event {
                    topic,
                    seq,
                    payload,
                } => {
                    shared
                        .broadcast_event(EventView {
                            topic,
                            seq,
                            payload,
                        })
                        .await;
                }
                ServerMessage::Error { error } => {
                    if !handshaked {
                        if let Some(tx) = welcome_tx.take() {
                            let _ = tx.send(Err(ClientError::Protocol(error)));
                        }
                        closed.store(true, Ordering::SeqCst);
                        shared.fail_pending(RequestError::Closed).await;
                        break;
                    }
                    let fatal = !matches!(error.code, ErrorCode::MalformedFrame);
                    if fatal {
                        closed.store(true, Ordering::SeqCst);
                        shared.fail_pending(RequestError::Protocol(error)).await;
                        break;
                    }
                }
                ServerMessage::Ping { id } => {
                    let pong = ClientMessage::Pong { id };
                    let _ = shared.send(&pong).await;
                }
                ServerMessage::Pong { id } => {
                    let sender = shared.pings.lock().await.remove(&id);
                    if let Some(sender) = sender {
                        let _ = sender.send(());
                    }
                }
                ServerMessage::Goodbye => {
                    closed.store(true, Ordering::SeqCst);
                    shared.fail_pending(RequestError::Closed).await;
                    break;
                }
            }
        }
        shared.close_events().await;
    })
}

#[derive(Debug)]
pub(super) enum AsyncFrameError {
    Io(io::Error),
    TooLarge,
}

/// Bounded async newline-frame reader mirroring the protocol crate's sync
/// implementation.
pub(super) async fn read_frame_async<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Vec<u8>>, AsyncFrameError> {
    let mut frame = Vec::new();
    loop {
        let available = reader.fill_buf().await.map_err(AsyncFrameError::Io)?;
        if available.is_empty() {
            if frame.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&byte| byte == b'\n') {
            if frame.len() + pos > MAX_FRAME_BYTES {
                let len = pos + 1;
                reader.consume(len);
                return Err(AsyncFrameError::TooLarge);
            }
            frame.extend_from_slice(&available[..pos]);
            let len = pos + 1;
            reader.consume(len);
            break;
        }
        let len = available.len();
        if frame.len() + len > MAX_FRAME_BYTES {
            reader.consume(len);
            return Err(AsyncFrameError::TooLarge);
        }
        frame.extend_from_slice(available);
        reader.consume(len);
    }
    if frame.last() == Some(&b'\r') {
        frame.pop();
    }
    Ok(Some(frame))
}

#[cfg(test)]
mod tests;
