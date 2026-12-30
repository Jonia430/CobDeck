//! Async protocol client for `cobdeck-server`.
//!
//! The client owns one bidirectional stream (today a child process's
//! stdin/stdout, later an SSH exec channel), performs the `hello`/`welcome`
//! handshake, routes responses to callers by request id, and answers server
//! heartbeat pings automatically.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use cob_server_protocol::{
    ClientMessage, ErrorCode, HealthResult, MAX_FRAME_BYTES, METHOD_EVENTS_SUBSCRIBE,
    METHOD_EVENTS_UNSUBSCRIBE, PROTOCOL_VERSION, ProtocolError, ServerMessage,
    SubscribeEventsParams, SubscribeEventsResult, UnsubscribeEventsParams, UnsubscribeEventsResult,
    decode, echo_params, echo_payload, encode,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;

mod command;
pub use command::{CommandConnection, connect_command};
mod transfers;
pub use transfers::{ResumedDownload};
mod agent;
mod runtime;
mod host;
mod local;
mod session;
pub use agent::*;
pub use host::*;
pub use local::LocalServer;
pub use session::*;

/// Default deadline for one RPC request.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Default deadline for the handshake.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Client identity sent in `hello`.
#[derive(Clone, Debug)]
pub struct ClientIdentity {
    pub client_version: String,
    pub capabilities: Vec<String>,
}

impl Default for ClientIdentity {
    fn default() -> Self {
        Self {
            client_version: env!("CARGO_PKG_VERSION").to_string(),
            capabilities: Vec::new(),
        }
    }
}

/// Failure of a client operation.
#[derive(Debug)]
pub enum ClientError {
    Io(io::Error),
    /// Structured error returned by the server (including handshake errors).
    Protocol(ProtocolError),
    /// The connection is closed or the server went away.
    Closed,
    Timeout,
    /// The server sent bytes that are not a valid protocol frame.
    Malformed(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "client I/O error: {error}"),
            Self::Protocol(error) => write!(f, "server error: {error}"),
            Self::Closed => write!(f, "connection closed"),
            Self::Timeout => write!(f, "request timed out"),
            Self::Malformed(message) => write!(f, "malformed server frame: {message}"),
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Protocol(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ClientError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone, Debug)]
enum RequestError {
    Protocol(ProtocolError),
    Closed,
}

struct Shared {
    writer: Mutex<Box<dyn AsyncWrite + Unpin + Send>>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<serde_json::Value, RequestError>>>>,
    pings: Mutex<HashMap<u64, oneshot::Sender<()>>>,
    events: Mutex<Vec<EventListener>>,
}

struct EventListener {
    sender: mpsc::UnboundedSender<EventView>,
    accepts: Box<dyn Fn(&EventView) -> bool + Send + Sync>,
}

/// One server-pushed event delivered to a subscriber.
#[derive(Clone, Debug, PartialEq)]
pub struct EventView {
    pub topic: String,
    pub seq: u64,
    pub payload: Value,
}

impl Shared {
    async fn broadcast_event(&self, event: EventView) {
        let mut senders = self.events.lock().await;
        senders.retain(|listener| !listener.sender.is_closed());
        // Terminal frames dwarf the other events. Route before cloning so
        // each unrelated pane, agent and workspace avoids a full JSON copy.
        let mut targets = senders.iter().filter(|l| (l.accepts)(&event));
        if let Some(first) = targets.next() {
            for listener in targets {
                let _ = listener.sender.send(event.clone());
            }
            let _ = first.sender.send(event);
        }
    }

    /// End every event receiver once no more server messages can arrive.
    async fn close_events(&self) {
        self.events.lock().await.clear();
    }
}

pub(crate) fn decode_result<R: DeserializeOwned>(
    method: &str,
    value: Value,
) -> Result<R, ClientError> {
    serde_json::from_value(value)
        .map_err(|error| ClientError::Malformed(format!("invalid {method} result: {error}")))
}

pub(crate) fn decode_payload<T: DeserializeOwned>(
    topic: &str,
    payload: &Value,
) -> Result<T, ClientError> {
    serde_json::from_value(payload.clone())
        .map_err(|error| ClientError::Malformed(format!("invalid {topic} payload: {error}")))
}

pub(crate) fn protocol_violation(message: impl Into<String>) -> ClientError {
    ClientError::Protocol(ProtocolError::new(ErrorCode::Internal, message))
}

impl Shared {
    async fn send(&self, message: &ClientMessage) -> Result<(), ClientError> {
        let mut bytes =
            encode(message).map_err(|error| ClientError::Malformed(error.to_string()))?;
        bytes.push(b'\n');
        let mut writer = self.writer.lock().await;
        writer.write_all(&bytes).await?;
        writer.flush().await?;
        Ok(())
    }

    async fn fail_pending(&self, error: RequestError) {
        let entries: Vec<_> = {
            let mut pending = self.pending.lock().await;
            pending.drain().collect()
        };
        for (_, sender) in entries {
            let _ = sender.send(Err(error.clone()));
        }
        let pings: Vec<_> = {
            let mut pings = self.pings.lock().await;
            pings.drain().collect()
        };
        for (_, sender) in pings {
            let _ = sender.send(());
        }
    }
}

/// Connected, handshaken protocol client.
pub struct Client {
    // Set by LocalServer only. A capability advertised over SSH is never
    // proof that this connection is safe for desktop control credentials.
    local: bool,
    service: tokio::sync::RwLock<Option<Arc<Client>>>,
    shared: Arc<Shared>,
    next_id: AtomicU64,
    closed: Arc<AtomicBool>,
    welcome: WelcomeView,
    reader_task: Option<JoinHandle<()>>,
}

impl Client {
    pub async fn attach_tree(&self) -> Result<cob_server_protocol::SessionSnapshot, ClientError> {
        use cob_server_protocol::*;
        self.request_typed(
            METHOD_TREE_ATTACH,
            &TreeAttach {
                session_id: DEFAULT_SESSION.into(),
            },
        )
        .await
    }
    pub async fn update_tree(
        &self,
        change: &cob_server_protocol::TreeUpdate,
    ) -> Result<u64, ClientError> {
        self.request_typed(cob_server_protocol::METHOD_TREE_UPDATE, change)
            .await
    }
    pub async fn rename_tree_workspace(
        &self,
        workspace_id: String,
        name: String,
    ) -> Result<bool, ClientError> {
        use cob_server_protocol::*;
        self.request_typed(METHOD_TREE_RENAME, &TreeRename { workspace_id, name })
            .await
    }
    pub async fn delete_workspace(&self, workspace_id: String) -> Result<bool, ClientError> {
        use cob_server_protocol::*;
        self.request_typed(METHOD_TREE_DELETE, &CloseWorkspaceParams { workspace_id })
            .await
    }
    pub async fn detach_workspace(&self, workspace_id: String) -> Result<bool, ClientError> {
        use cob_server_protocol::*;
        self.request_typed(METHOD_TREE_DETACH, &CloseWorkspaceParams { workspace_id })
            .await
    }
    pub async fn set_tree_retention(&self, idle_days: u32) -> Result<bool, ClientError> {
        use cob_server_protocol::*;
        self.request_typed(METHOD_TREE_RETENTION, &TreeRetention { idle_days })
            .await
    }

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

    pub fn welcome(&self) -> &WelcomeView {
        &self.welcome
    }

    pub fn is_local(&self) -> bool {
        self.local
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Send one RPC request and await its result.
    pub async fn request(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, ClientError> {
        self.request_with_timeout(method, params, DEFAULT_REQUEST_TIMEOUT)
            .await
    }

    pub async fn request_with_timeout(
        &self,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, ClientError> {
        self.request_cancellable(method, params, timeout, std::future::pending())
            .await?
            .ok_or(ClientError::Closed)
    }

    /// Cancel one in-flight request without closing the shared transport.
    /// Complete the request frame before racing the reply against cancellation:
    /// dropping a partially written frame would also corrupt unrelated RPCs.
    pub async fn request_cancellable(
        &self,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
        cancelled: impl std::future::Future<Output = ()>,
    ) -> Result<Option<serde_json::Value>, ClientError> {
        if self.is_closed() {
            return Err(ClientError::Closed);
        }
        self.routed_request(method, params, timeout, cancelled).await
    }

    async fn wire_request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancelled: impl std::future::Future<Output = ()>,
    ) -> Result<Option<Value>, ClientError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(ClientError::Closed);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.shared.pending.lock().await.insert(id, tx);
        let message = ClientMessage::Request {
            id,
            method: method.to_string(),
            params,
        };
        if let Err(error) = self.shared.send(&message).await {
            self.shared.pending.lock().await.remove(&id);
            return Err(error);
        }
        let result = tokio::select! {
            biased;
            reply = rx => return match reply {
                Ok(Ok(value)) => Ok(Some(value)),
                Ok(Err(RequestError::Protocol(error))) => Err(ClientError::Protocol(error)),
                Ok(Err(RequestError::Closed)) | Err(_) => Err(ClientError::Closed),
            },
            _ = cancelled => Ok(None),
            _ = tokio::time::sleep(timeout) => Err(ClientError::Timeout),
        };
        if self.shared.pending.lock().await.remove(&id).is_some() {
            let _ = self.shared.send(&ClientMessage::Cancel { id }).await;
        }
        result
    }

    /// Send one typed RPC request and decode its typed result.
    pub async fn request_typed<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<R, ClientError> {
        let params = serde_json::to_value(params)
            .map_err(|error| ClientError::Malformed(format!("invalid {method} params: {error}")))?;
        let value = self.request(method, params).await?;
        decode_result(method, value)
    }

    /// Receive server-pushed events. Each call registers an additional
    /// receiver; events start arriving after the next successful
    /// `events.subscribe`.
    pub async fn event_receiver(&self) -> mpsc::UnboundedReceiver<EventView> {
        self.events_matching(|_| true).await
    }

    /// Filter at dispatch, before copying payloads. A receiver registered
    /// concurrently with EOF is closed immediately, just like existing ones.
    pub async fn events_matching(
        &self,
        accepts: impl Fn(&EventView) -> bool + Send + Sync + 'static,
    ) -> mpsc::UnboundedReceiver<EventView> {
        let (sender, rx) = mpsc::unbounded_channel();
        let mut listeners = self.shared.events.lock().await;
        if !self.is_closed() {
            listeners.push(EventListener { sender, accepts: Box::new(accepts) });
        }
        rx
    }

    /// Subscribe this connection to every event topic for one workspace.
    /// Repeating a subscription merges its topic filter on the server.
    pub async fn subscribe_events(
        &self,
        workspace_id: &str,
    ) -> Result<SubscribeEventsResult, ClientError> {
        self.subscribe_events_topics(workspace_id, Vec::new()).await
    }

    /// Subscribe this connection to the listed event topics for one
    /// workspace; an empty list means all topics.
    pub async fn subscribe_events_topics(
        &self,
        workspace_id: &str,
        topics: Vec<String>,
    ) -> Result<SubscribeEventsResult, ClientError> {
        self.request_typed(
            METHOD_EVENTS_SUBSCRIBE,
            &SubscribeEventsParams {
                workspace_id: workspace_id.to_string(),
                topics,
            },
        )
        .await
    }

    /// Remove this connection's whole subscription for one workspace.
    pub async fn unsubscribe_events(
        &self,
        workspace_id: &str,
    ) -> Result<UnsubscribeEventsResult, ClientError> {
        self.unsubscribe_events_topics(workspace_id, Vec::new())
            .await
    }

    /// Remove the listed event topics from this connection's subscription for
    /// one workspace, keeping any other subscribed topics.
    pub async fn unsubscribe_events_topics(
        &self,
        workspace_id: &str,
        topics: Vec<String>,
    ) -> Result<UnsubscribeEventsResult, ClientError> {
        self.request_typed(
            METHOD_EVENTS_UNSUBSCRIBE,
            &UnsubscribeEventsParams {
                workspace_id: workspace_id.to_string(),
                topics,
            },
        )
        .await
    }

    /// `health` RPC.
    pub async fn health(&self) -> Result<HealthResult, ClientError> {
        let value = self.request("health", serde_json::json!({})).await?;
        serde_json::from_value(value).map_err(|error| {
            ClientError::Protocol(ProtocolError::new(
                ErrorCode::Internal,
                format!("invalid health result: {error}"),
            ))
        })
    }

    /// `echo` RPC: returns the exact JSON payload that was sent.
    pub async fn echo(&self, payload: serde_json::Value) -> Result<serde_json::Value, ClientError> {
        let result = self.request("echo", echo_params(payload)).await?;
        echo_payload(&result).map_err(ClientError::Protocol)
    }

    /// Client-initiated heartbeat probe.
    pub async fn ping(&self, timeout: Duration) -> Result<(), ClientError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(ClientError::Closed);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.shared.pings.lock().await.insert(id, tx);
        if let Err(error) = self.shared.send(&ClientMessage::Ping { id }).await {
            self.shared.pings.lock().await.remove(&id);
            return Err(error);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(ClientError::Closed),
            Err(_) => {
                self.shared.pings.lock().await.remove(&id);
                Err(ClientError::Timeout)
            }
        }
    }

    /// Send `goodbye`, close the write side and stop the reader task.
    pub async fn close(mut self) {
        self.closed.store(true, Ordering::SeqCst);
        self.shared.close_events().await;
        let _ = self.shared.send(&ClientMessage::Goodbye).await;
        {
            let mut writer = self.shared.writer.lock().await;
            let _ = writer.shutdown().await;
        }
        if let Some(task) = self.reader_task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(task) = self.reader_task.take() {
            task.abort();
        }
    }
}

/// Convenience view of the parsed `welcome` message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WelcomeView {
    pub protocol_version: u32,
    pub server_version: String,
    pub platform: cob_server_protocol::PlatformInfo,
    pub capabilities: Vec<String>,
    pub heartbeat_interval_ms: u64,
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
                ServerMessage::Response { id, mut result, mut error } => {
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
                                error = Some(ProtocolError::new(ErrorCode::MalformedFrame, e.to_string()));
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
enum AsyncFrameError {
    Io(io::Error),
    TooLarge,
}

/// Bounded async newline-frame reader mirroring the protocol crate's sync
/// implementation.
async fn read_frame_async<R: AsyncBufRead + Unpin>(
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
