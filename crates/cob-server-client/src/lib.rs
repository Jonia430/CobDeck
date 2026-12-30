//! Async protocol client for `cobdeck-server`.
//!
//! The client owns one bidirectional stream (today a child process's
//! stdin/stdout, later an SSH exec channel), performs the `hello`/`welcome`
//! handshake, routes responses to callers by request id, and answers server
//! heartbeat pings automatically.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use cob_server_protocol::{
    ClientMessage, DownloadBeginParams, DownloadBeginResult, DownloadCancelParams,
    DownloadChunkParams, DownloadFinishParams, DownloadStatusParams, DownloadStatusResult,
    ErrorCode, FileBytes, FileChunk, FileWriteResult, HealthResult, MAX_FRAME_BYTES,
    METHOD_EVENTS_SUBSCRIBE, METHOD_EVENTS_UNSUBSCRIBE, METHOD_FILES_DOWNLOAD_BEGIN,
    METHOD_FILES_DOWNLOAD_CANCEL, METHOD_FILES_DOWNLOAD_CHUNK, METHOD_FILES_DOWNLOAD_FINISH,
    METHOD_FILES_DOWNLOAD_STATUS, METHOD_FILES_UPLOAD_BEGIN, METHOD_FILES_UPLOAD_CANCEL,
    METHOD_FILES_UPLOAD_CHUNK, METHOD_FILES_UPLOAD_FINISH, METHOD_FILES_UPLOAD_STATUS,
    OperationResult, PROTOCOL_VERSION, ProtocolError, ServerMessage, SubscribeEventsParams,
    SubscribeEventsResult, UnsubscribeEventsParams, UnsubscribeEventsResult, UploadBeginParams,
    UploadBeginResult, UploadCancelParams, UploadChunkParams, UploadFinishParams, UploadProgress,
    UploadStatusParams, UploadStatusResult, decode, decode_file_bytes, echo_params, echo_payload,
    encode, encode_file_bytes,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;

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

/// Complete file bytes returned by [`Client::resume_download`].
///
/// [`DownloadStatusResult`] does not carry the pinned revision's `etag` or
/// `mtime`; callers that need them must keep the result of their earlier
/// [`Client::download_begin`] call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumedDownload {
    pub workspace_id: String,
    pub path: String,
    pub size: u64,
    pub bytes: Vec<u8>,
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

    /// Open a chunked upload session. Repeating the same parameters with the same
    /// `idempotency_key` returns the original session instead of opening a new
    /// one; use [`Self::upload_status`] to read its current progress.
    pub async fn upload_begin(
        &self,
        params: &UploadBeginParams,
    ) -> Result<UploadBeginResult, ClientError> {
        self.request_typed(METHOD_FILES_UPLOAD_BEGIN, params).await
    }

    /// Read the current received offset of an open upload session.
    pub async fn upload_status(&self, upload_id: &str) -> Result<UploadStatusResult, ClientError> {
        self.request_typed(
            METHOD_FILES_UPLOAD_STATUS,
            &UploadStatusParams {
                upload_id: upload_id.to_string(),
            },
        )
        .await
    }

    /// Append bytes at `offset`; an identical retry of already-received bytes
    /// is accepted as a no-op by the server. The optional idempotency key
    /// replays the cached progress for an identical chunk request.
    pub async fn upload_chunk(
        &self,
        upload_id: &str,
        offset: u64,
        bytes: &[u8],
        idempotency_key: Option<&str>,
    ) -> Result<UploadProgress, ClientError> {
        self.request_typed(
            METHOD_FILES_UPLOAD_CHUNK,
            &UploadChunkParams {
                upload_id: upload_id.to_string(),
                offset,
                data: encode_file_bytes(bytes),
                idempotency_key: idempotency_key.map(str::to_string),
            },
        )
        .await
    }

    /// Finish an upload session and return its write metadata.
    pub async fn upload_finish(
        &self,
        upload_id: &str,
        idempotency_key: Option<&str>,
    ) -> Result<FileWriteResult, ClientError> {
        self.request_typed(
            METHOD_FILES_UPLOAD_FINISH,
            &UploadFinishParams {
                upload_id: upload_id.to_string(),
                idempotency_key: idempotency_key.map(str::to_string),
            },
        )
        .await
    }

    /// Cancel an open upload session and discard its staged bytes. Cancelling
    /// an unknown or already-finished session also succeeds without effect.
    pub async fn upload_cancel(&self, upload_id: &str) -> Result<OperationResult, ClientError> {
        self.request_typed(
            METHOD_FILES_UPLOAD_CANCEL,
            &UploadCancelParams {
                upload_id: upload_id.to_string(),
            },
        )
        .await
    }

    /// Upload raw bytes with the chunked transfer RPCs and return the final
    /// write metadata. A failed transfer cancels its server-side session.
    pub async fn upload_bytes(
        &self,
        workspace_id: &str,
        path: &str,
        bytes: &[u8],
        expected_etag: Option<&str>,
        force: bool,
    ) -> Result<FileWriteResult, ClientError> {
        let begin = self
            .upload_begin(&UploadBeginParams {
                workspace_id: workspace_id.to_string(),
                path: path.to_string(),
                size: Some(bytes.len() as u64),
                expected_etag: expected_etag.map(str::to_string),
                force,
                idempotency_key: None,
            })
            .await?;
        let chunk_size = usize::try_from(begin.chunk_size)
            .unwrap_or(usize::MAX)
            .max(1);
        let mut offset = 0usize;
        for chunk in bytes.chunks(chunk_size) {
            let result = self
                .upload_chunk(&begin.upload_id, offset as u64, chunk, None)
                .await;
            if let Err(error) = result {
                let _ = self.upload_cancel(&begin.upload_id).await;
                return Err(error);
            }
            offset += chunk.len();
        }
        self.upload_finish(&begin.upload_id, None).await
    }

    /// Continue an open upload session using the complete `bytes` payload,
    /// starting at the server's reported `received` offset, then finish it.
    /// Unlike [`Self::upload_bytes`], errors leave the session open so a later
    /// call can resume again.
    pub async fn resume_upload(
        &self,
        upload_id: &str,
        bytes: &[u8],
    ) -> Result<FileWriteResult, ClientError> {
        let status = self.upload_status(upload_id).await?;
        let mut offset = usize::try_from(status.received).map_err(|_| {
            ClientError::Protocol(ProtocolError::new(
                ErrorCode::InvalidParams,
                "received byte count exceeds the local buffer",
            ))
        })?;
        if offset > bytes.len() {
            return Err(ClientError::Protocol(ProtocolError::new(
                ErrorCode::InvalidParams,
                format!(
                    "upload already received {offset} bytes, more than the supplied {}",
                    bytes.len()
                ),
            )));
        }
        if let Some(expected) = &status.prefix_sha1 {
            use sha1::{Digest, Sha1};
            let actual: String = Sha1::digest(&bytes[..offset])
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            if &actual != expected || status.size.is_some_and(|size| size != bytes.len() as u64) {
                return Err(ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Conflict,
                    "upload source differs from the staged prefix or declared size",
                )));
            }
        }
        let chunk_size = usize::try_from(status.chunk_size)
            .unwrap_or(usize::MAX)
            .max(1);
        while offset < bytes.len() {
            let end = offset.saturating_add(chunk_size).min(bytes.len());
            let previous = offset;
            let progress = self
                .upload_chunk(upload_id, offset as u64, &bytes[offset..end], None)
                .await?;
            offset = usize::try_from(progress.received).map_err(|_| {
                ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Internal,
                    "server reported an invalid upload offset",
                ))
            })?;
            if offset <= previous {
                return Err(ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Internal,
                    "server did not advance the upload offset",
                )));
            }
        }
        self.upload_finish(upload_id, None).await
    }

    /// Open a range-download session pinned to the file's current revision.
    pub async fn download_begin(
        &self,
        params: &DownloadBeginParams,
    ) -> Result<DownloadBeginResult, ClientError> {
        self.request_typed(METHOD_FILES_DOWNLOAD_BEGIN, params)
            .await
    }

    /// Read one range from an open download session.
    pub async fn download_chunk(
        &self,
        download_id: &str,
        offset: u64,
        length: u32,
    ) -> Result<FileChunk, ClientError> {
        self.request_typed(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &DownloadChunkParams {
                download_id: download_id.to_string(),
                offset,
                length,
            },
        )
        .await
    }

    /// Read the current transferred byte count of an open download session.
    pub async fn download_status(
        &self,
        download_id: &str,
    ) -> Result<DownloadStatusResult, ClientError> {
        self.request_typed(
            METHOD_FILES_DOWNLOAD_STATUS,
            &DownloadStatusParams {
                download_id: download_id.to_string(),
            },
        )
        .await
    }

    /// Finish a download session and release its pinned revision.
    pub async fn download_finish(&self, download_id: &str) -> Result<OperationResult, ClientError> {
        self.request_typed(
            METHOD_FILES_DOWNLOAD_FINISH,
            &DownloadFinishParams {
                download_id: download_id.to_string(),
            },
        )
        .await
    }

    /// Cancel an open download session. Cancelling an unknown or already-closed
    /// session also succeeds without effect.
    pub async fn download_cancel(&self, download_id: &str) -> Result<OperationResult, ClientError> {
        self.request_typed(
            METHOD_FILES_DOWNLOAD_CANCEL,
            &DownloadCancelParams {
                download_id: download_id.to_string(),
            },
        )
        .await
    }

    /// Download one file in chunks and return its raw bytes with the
    /// revision metadata of the opened download session. A failed transfer
    /// cancels its server-side session.
    pub async fn download_bytes(
        &self,
        workspace_id: &str,
        path: &str,
    ) -> Result<FileBytes, ClientError> {
        let begin = self
            .download_begin(&DownloadBeginParams {
                workspace_id: workspace_id.to_string(),
                path: path.to_string(),
            })
            .await?;
        let chunk_size = u64::from(begin.chunk_size.max(1));
        let mut offset = 0u64;
        let mut bytes = Vec::new();
        loop {
            let length = if offset < begin.size {
                (begin.size - offset).min(chunk_size)
            } else {
                chunk_size
            };
            let chunk = match self
                .download_chunk(
                    &begin.download_id,
                    offset,
                    u32::try_from(length).unwrap_or(u32::MAX),
                )
                .await
            {
                Ok(chunk) => chunk,
                Err(error) => {
                    let _ = self.download_cancel(&begin.download_id).await;
                    return Err(error);
                }
            };
            let data = match decode_download_chunk(&chunk) {
                Ok(data) => data,
                Err(error) => {
                    let _ = self.download_cancel(&begin.download_id).await;
                    return Err(error);
                }
            };
            let received = data.len() as u64;
            bytes.extend_from_slice(&data);
            offset = offset.saturating_add(received);
            if chunk.eof || received == 0 {
                break;
            }
        }
        self.download_finish(&begin.download_id).await?;
        Ok(FileBytes {
            workspace_id: begin.workspace_id,
            path: begin.path,
            etag: begin.etag,
            mtime: begin.mtime,
            size: begin.size,
            data: encode_file_bytes(&bytes),
        })
    }

    /// Continue an open download session using `partial`, the contiguous
    /// prefix already received from offset 0, then finish the session and
    /// return the complete raw file bytes. The pinned revision's `etag` and
    /// `mtime` are not part of [`DownloadStatusResult`]; callers that need
    /// them must keep the result of their earlier [`Self::download_begin`]
    /// call. Unlike [`Self::download_bytes`], errors leave the session open
    /// so a later call can resume again.
    pub async fn resume_download(
        &self,
        download_id: &str,
        partial: &[u8],
    ) -> Result<ResumedDownload, ClientError> {
        self.resume_download_with_progress(download_id, partial, |_, _| {})
            .await
    }

    /// Like [`Self::resume_download`], calling `progress(transferred, size)`
    /// after each received chunk that advances the transfer past `partial`,
    /// where `size` is the pinned download size from `files.download.status`.
    /// Validation failures and rejected chunks never invoke `progress`; errors
    /// keep the same session-open semantics as [`Self::resume_download`].
    pub async fn resume_download_with_progress<P>(
        &self,
        download_id: &str,
        partial: &[u8],
        mut progress: P,
    ) -> Result<ResumedDownload, ClientError>
    where
        P: FnMut(u64, u64),
    {
        let status = self.download_status(download_id).await?;
        let partial_len = partial.len() as u64;
        if partial_len > status.size {
            return Err(ClientError::Protocol(ProtocolError::new(
                ErrorCode::InvalidParams,
                format!(
                    "partial data has {partial_len} bytes, more than the pinned download size {}",
                    status.size
                ),
            )));
        }
        // `status.transferred` counts bytes returned by this session, not
        // the next file offset; `partial` determines where the missing range
        // starts.
        let chunk_size = u64::from(status.chunk_size.max(1));
        let mut bytes = Vec::new();
        bytes.extend_from_slice(partial);
        let mut offset = partial_len;
        while offset < status.size {
            let length = (status.size - offset).min(chunk_size);
            let chunk = self
                .download_chunk(
                    download_id,
                    offset,
                    u32::try_from(length).unwrap_or(u32::MAX),
                )
                .await?;
            if chunk.offset != offset {
                return Err(ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Internal,
                    format!(
                        "download chunk offset {} does not match requested offset {offset}",
                        chunk.offset
                    ),
                )));
            }
            let data = decode_download_chunk(&chunk)?;
            if data.is_empty() {
                return Err(ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Internal,
                    "server returned an empty download chunk before the pinned size",
                )));
            }
            let next_offset = offset.saturating_add(data.len() as u64);
            if next_offset > status.size {
                return Err(ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Internal,
                    "server returned more download bytes than the pinned size",
                )));
            }
            if chunk.eof && next_offset < status.size {
                return Err(ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Internal,
                    "download chunk ended before the pinned size",
                )));
            }
            bytes.extend_from_slice(&data);
            offset = next_offset;
            progress(offset, status.size);
        }
        self.download_finish(download_id).await?;
        Ok(ResumedDownload {
            workspace_id: status.workspace_id,
            path: status.path,
            size: status.size,
            bytes,
        })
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

/// Spawn a local server process and handshake over its stdio.
pub struct CommandConnection {
    pub client: Client,
    pub welcome: WelcomeView,
    pub child: Child,
}

/// Spawn `command` with piped stdio and connect a client to it.
pub async fn connect_command(
    command: &mut Command,
    identity: ClientIdentity,
) -> Result<CommandConnection, ClientError> {
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| ClientError::Io(io::Error::other("child process has no stdin pipe")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ClientError::Io(io::Error::other("child process has no stdout pipe")))?;
    let stream = ChildIo { stdin, stdout };
    match Client::connect(stream, identity).await {
        Ok((client, welcome)) => Ok(CommandConnection {
            client,
            welcome,
            child,
        }),
        Err(error) => {
            let _ = child.kill().await;
            Err(error)
        }
    }
}

struct ChildIo {
    stdin: ChildStdin,
    stdout: ChildStdout,
}

impl AsyncRead for ChildIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdout).poll_read(cx, buf)
    }
}

impl AsyncWrite for ChildIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stdin).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_shutdown(cx)
    }
}

fn decode_download_chunk(chunk: &FileChunk) -> Result<Vec<u8>, ClientError> {
    decode_file_bytes(&chunk.data).map_err(ClientError::Protocol)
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
mod tests {
    use super::*;
    use cob_server_protocol::{
        AgentChangedEnvelope, AgentDiscoveryEntry, AgentDiscoveryResult, AgentHealthDto,
        AgentIdentity, AgentListResult, AgentRespondResult, AgentSnapshot, AgentStatusDto,
        HostDirEntry, HostDirResult, HostInfoResult, HostListDirsResult, METHOD_AGENT_DISCOVER,
        METHOD_AGENT_LIST, METHOD_AGENT_RESPOND, METHOD_AGENT_SEEN, METHOD_AGENT_SNAPSHOT,
        METHOD_HOST_CANONICAL_DIR, METHOD_HOST_INFO, METHOD_HOST_LIST_DIRS, METHOD_SESSION_ACK,
        METHOD_SESSION_ATTACH, METHOD_SESSION_CLOSE, METHOD_SESSION_CREATE, METHOD_SESSION_DETACH,
        METHOD_SESSION_INPUT, METHOD_SESSION_LIST, METHOD_SESSION_RESIZE,
        METHOD_SESSION_SET_PALETTE, METHOD_TERMINAL_SNAPSHOT, OperationResult, PendingInteraction,
        ProgramStateDto, ProgramStatusRecord, SessionAckParams, SessionAttachMode,
        SessionAttachParams, SessionAttachResult, SessionCreateParams, SessionCreateResult,
        SessionDetachParams, SessionEventDto, SessionEventEnvelope, SessionInfo, SessionInput,
        SessionInputParams, SessionListResult, SessionResizeParams, SessionSetPaletteParams,
        TOPIC_AGENT_CHANGED, TOPIC_FILES_CHANGED, TOPIC_SESSION_EVENT, TOPIC_TERMINAL_DELTA,
        TOPIC_TERMINAL_SNAPSHOT, TerminalDeltaEnvelope, TerminalFrame, TerminalFrameDelta,
        TerminalPalette, TerminalSnapshotEnvelope, TerminalSnapshotParams, TerminalSnapshotResult,
    };
    use cob_term_core::{CellData, Frame, FrameData, FrameDelta, Palette};
    use serde_json::json;
    use tokio::io::{AsyncWriteExt, DuplexStream, duplex};

    const DOWNLOAD_ID: &str = "download-1";

    struct ScriptServer {
        reader: BufReader<tokio::io::ReadHalf<DuplexStream>>,
        writer: tokio::io::WriteHalf<DuplexStream>,
    }

    impl ScriptServer {
        async fn read_client_message(&mut self) -> ClientMessage {
            let frame = read_frame_async(&mut self.reader)
                .await
                .expect("read frame")
                .expect("stream closed");
            decode(&frame).expect("decode client message")
        }

        async fn send_server_message(&mut self, message: &ServerMessage) {
            let mut bytes = encode(message).unwrap();
            bytes.push(b'\n');
            self.writer.write_all(&bytes).await.unwrap();
            self.writer.flush().await.unwrap();
        }

        async fn handshake(&mut self) {
            let hello = self.read_client_message().await;
            assert!(matches!(hello, ClientMessage::Hello { .. }));
            let welcome = ServerMessage::Welcome {
                protocol_version: PROTOCOL_VERSION,
                server_version: "0.2.4".into(),
                platform: cob_server_protocol::PlatformInfo {
                    os: "linux".into(),
                    arch: "x86_64".into(),
                },
                capabilities: Vec::new(),
                heartbeat_interval_ms: 50,
            };
            self.send_server_message(&welcome).await;
        }

        async fn expect_request(&mut self, method: &str) -> (u64, Value) {
            match self.read_client_message().await {
                ClientMessage::Request {
                    id,
                    method: actual,
                    params,
                } => {
                    assert_eq!(actual, method);
                    (id, params)
                }
                other => panic!("expected {method} request, got {other:?}"),
            }
        }

        async fn reply_ok<T: Serialize>(&mut self, id: u64, result: &T) {
            let value = serde_json::to_value(result).unwrap();
            self.send_server_message(&ServerMessage::response_ok(id, value))
                .await;
        }

        async fn reply_error(&mut self, id: u64, error: ProtocolError) {
            self.send_server_message(&ServerMessage::response_err(id, error))
                .await;
        }

        async fn send_event(&mut self, topic: &str, seq: u64, payload: Value) {
            self.send_server_message(&ServerMessage::Event {
                topic: topic.to_string(),
                seq,
                payload,
            })
            .await;
        }

        async fn send_session_delta(&mut self, event_seq: u64, envelope: &TerminalDeltaEnvelope) {
            self.send_event(
                TOPIC_TERMINAL_DELTA,
                event_seq,
                serde_json::to_value(envelope).unwrap(),
            )
            .await;
        }

        async fn send_session_snapshot(
            &mut self,
            event_seq: u64,
            envelope: &TerminalSnapshotEnvelope,
        ) {
            self.send_event(
                TOPIC_TERMINAL_SNAPSHOT,
                event_seq,
                serde_json::to_value(envelope).unwrap(),
            )
            .await;
        }

        async fn send_session_event(&mut self, event_seq: u64, envelope: &SessionEventEnvelope) {
            self.send_event(
                TOPIC_SESSION_EVENT,
                event_seq,
                serde_json::to_value(envelope).unwrap(),
            )
            .await;
        }

        async fn send_agent_changed(&mut self, event_seq: u64, envelope: &AgentChangedEnvelope) {
            self.send_event(
                TOPIC_AGENT_CHANGED,
                event_seq,
                serde_json::to_value(envelope).unwrap(),
            )
            .await;
        }

        async fn drain_until_goodbye(&mut self) -> Vec<String> {
            let mut methods = Vec::new();
            loop {
                let frame = match read_frame_async(&mut self.reader).await {
                    Ok(Some(frame)) => frame,
                    _ => break,
                };
                match decode::<ClientMessage>(&frame).unwrap() {
                    ClientMessage::Request { id, method, .. } => {
                        methods.push(method);
                        self.reply_error(
                            id,
                            ProtocolError::new(ErrorCode::InvalidParams, "unexpected request"),
                        )
                        .await;
                    }
                    ClientMessage::Goodbye => break,
                    _ => {}
                }
            }
            methods
        }
    }

    async fn scripted_client<F, Fut>(script: F) -> (Client, JoinHandle<()>)
    where
        F: FnOnce(ScriptServer) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        let (client_side, server_side) = duplex(64 * 1024);
        let server = tokio::spawn(async move {
            let (read_half, write_half) = tokio::io::split(server_side);
            let mut server = ScriptServer {
                reader: BufReader::new(read_half),
                writer: write_half,
            };
            server.handshake().await;
            script(server).await;
        });
        let (client, _) = Client::connect(client_side, ClientIdentity::default())
            .await
            .unwrap();
        (client, server)
    }

    #[tokio::test]
    async fn cancelling_one_search_sends_its_id_and_keeps_the_stream_usable() {
        let (sent, received) = oneshot::channel();
        let (client, server) = scripted_client(move |mut server| async move {
            let (id, _) = server.expect_request("files.search").await;
            sent.send(()).unwrap();
            assert!(matches!(server.read_client_message().await,
                ClientMessage::Cancel { id: cancelled } if cancelled == id));
            server.reply_ok(id, &"late").await;
            let (next, _) = server.expect_request("files.find").await;
            server.reply_ok(next, &"current").await;
        })
        .await;
        let result = client
            .request_cancellable("files.search", Value::Null, Duration::from_secs(2), async {
                received.await.unwrap()
            })
            .await
            .unwrap();
        assert!(result.is_none());
        assert!(client.shared.pending.lock().await.is_empty());
        assert_eq!(
            client.request("files.find", Value::Null).await.unwrap(),
            "current"
        );
        server.await.unwrap();
    }

    fn download_status_result(
        size: u64,
        chunk_size: u32,
        transferred: u64,
    ) -> DownloadStatusResult {
        DownloadStatusResult {
            download_id: DOWNLOAD_ID.into(),
            workspace_id: "workspace-1".into(),
            path: "file.bin".into(),
            transferred,
            size,
            chunk_size,
        }
    }

    fn download_chunk_result(offset: u64, bytes: &[u8], eof: bool) -> FileChunk {
        FileChunk {
            download_id: DOWNLOAD_ID.into(),
            offset,
            data: encode_file_bytes(bytes),
            eof,
        }
    }

    async fn expect_download_status(server: &mut ScriptServer, status: DownloadStatusResult) {
        let (id, params) = server.expect_request(METHOD_FILES_DOWNLOAD_STATUS).await;
        let params: DownloadStatusParams = serde_json::from_value(params).unwrap();
        assert_eq!(params.download_id, DOWNLOAD_ID);
        server.reply_ok(id, &status).await;
    }

    async fn expect_download_chunk(server: &mut ScriptServer, offset: u64, length: u32) -> u64 {
        let (id, params) = server.expect_request(METHOD_FILES_DOWNLOAD_CHUNK).await;
        let params: DownloadChunkParams = serde_json::from_value(params).unwrap();
        assert_eq!(params.download_id, DOWNLOAD_ID);
        assert_eq!(params.offset, offset);
        assert_eq!(params.length, length);
        id
    }

    async fn expect_download_finish(server: &mut ScriptServer) {
        let (id, params) = server.expect_request(METHOD_FILES_DOWNLOAD_FINISH).await;
        let params: DownloadFinishParams = serde_json::from_value(params).unwrap();
        assert_eq!(params.download_id, DOWNLOAD_ID);
        server.reply_ok(id, &OperationResult::ok()).await;
    }

    #[test]
    fn child_io_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<ChildIo>();
    }

    #[tokio::test]
    async fn resume_download_appends_missing_chunks_from_partial() {
        let payload = b"abcdefghijklmnopqrstuvwxyz";
        let (client, server) = scripted_client(move |mut server| async move {
            expect_download_status(
                &mut server,
                download_status_result(payload.len() as u64, 10, 0),
            )
            .await;
            let id = expect_download_chunk(&mut server, 7, 10).await;
            let chunk = download_chunk_result(7, &payload[7..17], false);
            server.reply_ok(id, &chunk).await;
            let id = expect_download_chunk(&mut server, 17, 9).await;
            let chunk = download_chunk_result(17, &payload[17..26], true);
            server.reply_ok(id, &chunk).await;
            expect_download_finish(&mut server).await;
        })
        .await;

        let resumed = client
            .resume_download(DOWNLOAD_ID, &payload[..7])
            .await
            .unwrap();
        assert_eq!(resumed.workspace_id, "workspace-1");
        assert_eq!(resumed.path, "file.bin");
        assert_eq!(resumed.size, payload.len() as u64);
        assert_eq!(resumed.bytes, payload.as_slice());
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resume_download_with_empty_partial_downloads_full_file() {
        let payload = b"abcde";
        let (client, server) = scripted_client(move |mut server| async move {
            expect_download_status(&mut server, download_status_result(5, 4, 0)).await;
            let id = expect_download_chunk(&mut server, 0, 4).await;
            let chunk = download_chunk_result(0, &payload[..4], false);
            server.reply_ok(id, &chunk).await;
            let id = expect_download_chunk(&mut server, 4, 1).await;
            let chunk = download_chunk_result(4, &payload[4..], true);
            server.reply_ok(id, &chunk).await;
            expect_download_finish(&mut server).await;
        })
        .await;

        let resumed = client.resume_download(DOWNLOAD_ID, b"").await.unwrap();
        assert_eq!(resumed.size, 5);
        assert_eq!(resumed.bytes, payload.as_slice());
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resume_download_finishes_zero_byte_file_without_chunks() {
        let (client, server) = scripted_client(|mut server| async move {
            expect_download_status(&mut server, download_status_result(0, 8, 0)).await;
            expect_download_finish(&mut server).await;
        })
        .await;

        let resumed = client.resume_download(DOWNLOAD_ID, b"").await.unwrap();
        assert_eq!(resumed.workspace_id, "workspace-1");
        assert_eq!(resumed.path, "file.bin");
        assert_eq!(resumed.size, 0);
        assert!(resumed.bytes.is_empty());
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resume_download_rejects_partial_larger_than_size() {
        let (client, server) = scripted_client(|mut server| async move {
            expect_download_status(&mut server, download_status_result(3, 8, 0)).await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        })
        .await;

        let error = client
            .resume_download(DOWNLOAD_ID, b"abcd")
            .await
            .unwrap_err();
        match error {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::InvalidParams);
                assert!(error.message.contains("partial"), "{}", error.message);
                assert!(error.message.contains('3'), "{}", error.message);
            }
            other => panic!("expected invalid_params, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resume_download_keeps_session_open_after_chunk_error() {
        let payload = b"0123456789";
        let (client, server) = scripted_client(move |mut server| async move {
            expect_download_status(&mut server, download_status_result(10, 4, 0)).await;
            let id = expect_download_chunk(&mut server, 3, 4).await;
            server
                .reply_error(
                    id,
                    ProtocolError::new(ErrorCode::Internal, "transient chunk failure"),
                )
                .await;

            expect_download_status(&mut server, download_status_result(10, 4, 0)).await;
            let id = expect_download_chunk(&mut server, 3, 4).await;
            let chunk = download_chunk_result(3, &payload[3..7], false);
            server.reply_ok(id, &chunk).await;
            let id = expect_download_chunk(&mut server, 7, 3).await;
            let chunk = download_chunk_result(7, &payload[7..10], true);
            server.reply_ok(id, &chunk).await;
            expect_download_finish(&mut server).await;
        })
        .await;

        let partial = &payload[..3];
        let first = client.resume_download(DOWNLOAD_ID, partial).await;
        match first {
            Err(ClientError::Protocol(error)) => {
                assert_eq!(error.code, ErrorCode::Internal);
                assert_eq!(error.message, "transient chunk failure");
            }
            other => panic!("expected chunk error, got {other:?}"),
        }
        let resumed = client.resume_download(DOWNLOAD_ID, partial).await.unwrap();
        assert_eq!(resumed.size, 10);
        assert_eq!(resumed.bytes, payload.as_slice());
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resume_download_rejects_non_advancing_empty_chunk() {
        let (client, server) = scripted_client(|mut server| async move {
            expect_download_status(&mut server, download_status_result(5, 4, 0)).await;
            let id = expect_download_chunk(&mut server, 0, 4).await;
            let chunk = download_chunk_result(0, b"", false);
            server.reply_ok(id, &chunk).await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        })
        .await;

        let error = client.resume_download(DOWNLOAD_ID, b"").await.unwrap_err();
        match error {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::Internal);
                assert!(error.message.contains("empty"), "{}", error.message);
            }
            other => panic!("expected empty-chunk error, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resume_download_maps_invalid_base64_to_protocol_error() {
        let (client, server) = scripted_client(|mut server| async move {
            expect_download_status(&mut server, download_status_result(4, 4, 0)).await;
            let id = expect_download_chunk(&mut server, 0, 4).await;
            let chunk = FileChunk {
                download_id: DOWNLOAD_ID.into(),
                offset: 0,
                data: "!!!not-base64!!!".into(),
                eof: false,
            };
            server.reply_ok(id, &chunk).await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        })
        .await;

        let error = client.resume_download(DOWNLOAD_ID, b"").await.unwrap_err();
        match error {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::InvalidParams);
                assert!(
                    error.message.contains("invalid base64"),
                    "{}",
                    error.message
                );
            }
            other => panic!("expected invalid base64 protocol error, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resume_download_rejects_mismatched_chunk_offset() {
        let (client, server) = scripted_client(|mut server| async move {
            expect_download_status(&mut server, download_status_result(5, 4, 0)).await;
            let id = expect_download_chunk(&mut server, 0, 4).await;
            let chunk = download_chunk_result(2, b"abcd", false);
            server.reply_ok(id, &chunk).await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        })
        .await;

        let error = client.resume_download(DOWNLOAD_ID, b"").await.unwrap_err();
        match error {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::Internal);
                assert!(error.message.contains("offset"), "{}", error.message);
            }
            other => panic!("expected offset mismatch error, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resume_download_with_progress_reports_each_advancing_chunk() {
        let payload = b"abcdefghijklmnopqrstuvwxyz";
        let (client, server) = scripted_client(move |mut server| async move {
            expect_download_status(
                &mut server,
                download_status_result(payload.len() as u64, 10, 0),
            )
            .await;
            let id = expect_download_chunk(&mut server, 7, 10).await;
            let chunk = download_chunk_result(7, &payload[7..17], false);
            server.reply_ok(id, &chunk).await;
            let id = expect_download_chunk(&mut server, 17, 9).await;
            let chunk = download_chunk_result(17, &payload[17..26], true);
            server.reply_ok(id, &chunk).await;
            expect_download_finish(&mut server).await;
        })
        .await;

        let mut progress = Vec::new();
        let resumed = client
            .resume_download_with_progress(DOWNLOAD_ID, &payload[..7], |done, total| {
                progress.push((done, total))
            })
            .await
            .unwrap();
        assert_eq!(resumed.bytes, payload.as_slice());
        assert_eq!(progress, vec![(17, 26), (26, 26)]);
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resume_download_with_progress_empty_partial_reports_from_first_chunk() {
        let payload = b"abcde";
        let (client, server) = scripted_client(move |mut server| async move {
            expect_download_status(&mut server, download_status_result(5, 4, 0)).await;
            let id = expect_download_chunk(&mut server, 0, 4).await;
            let chunk = download_chunk_result(0, &payload[..4], false);
            server.reply_ok(id, &chunk).await;
            let id = expect_download_chunk(&mut server, 4, 1).await;
            let chunk = download_chunk_result(4, &payload[4..], true);
            server.reply_ok(id, &chunk).await;
            expect_download_finish(&mut server).await;
        })
        .await;

        let mut progress = Vec::new();
        let resumed = client
            .resume_download_with_progress(DOWNLOAD_ID, b"", |done, total| {
                progress.push((done, total))
            })
            .await
            .unwrap();
        assert_eq!(resumed.bytes, payload.as_slice());
        assert_eq!(progress, vec![(4, 5), (5, 5)]);
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resume_download_with_progress_retries_after_error_keeping_session_open() {
        let payload = b"0123456789";
        let (client, server) = scripted_client(move |mut server| async move {
            expect_download_status(&mut server, download_status_result(10, 4, 0)).await;
            let id = expect_download_chunk(&mut server, 3, 4).await;
            server
                .reply_error(
                    id,
                    ProtocolError::new(ErrorCode::Internal, "transient chunk failure"),
                )
                .await;

            expect_download_status(&mut server, download_status_result(10, 4, 0)).await;
            let id = expect_download_chunk(&mut server, 3, 4).await;
            let chunk = download_chunk_result(3, &payload[3..7], false);
            server.reply_ok(id, &chunk).await;
            let id = expect_download_chunk(&mut server, 7, 3).await;
            let chunk = download_chunk_result(7, &payload[7..10], true);
            server.reply_ok(id, &chunk).await;
            expect_download_finish(&mut server).await;
        })
        .await;

        let partial = &payload[..3];
        let mut first_progress = Vec::new();
        let first = client
            .resume_download_with_progress(DOWNLOAD_ID, partial, |done, total| {
                first_progress.push((done, total))
            })
            .await;
        match first {
            Err(ClientError::Protocol(error)) => {
                assert_eq!(error.code, ErrorCode::Internal);
                assert_eq!(error.message, "transient chunk failure");
            }
            other => panic!("expected chunk error, got {other:?}"),
        }
        assert!(first_progress.is_empty());

        let mut progress = Vec::new();
        let resumed = client
            .resume_download_with_progress(DOWNLOAD_ID, partial, |done, total| {
                progress.push((done, total))
            })
            .await
            .unwrap();
        assert_eq!(resumed.bytes, payload.as_slice());
        assert_eq!(progress, vec![(7, 10), (10, 10)]);
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resume_download_with_progress_rejects_validation_errors_without_progress() {
        let (client, server) = scripted_client(|mut server| async move {
            expect_download_status(&mut server, download_status_result(3, 8, 0)).await;

            expect_download_status(&mut server, download_status_result(4, 4, 0)).await;
            let id = expect_download_chunk(&mut server, 0, 4).await;
            let chunk = download_chunk_result(0, b"abcde", false);
            server.reply_ok(id, &chunk).await;

            expect_download_status(&mut server, download_status_result(10, 4, 0)).await;
            let id = expect_download_chunk(&mut server, 0, 4).await;
            let chunk = download_chunk_result(0, b"abcd", true);
            server.reply_ok(id, &chunk).await;

            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        })
        .await;

        let mut progress = Vec::new();
        let oversized = client
            .resume_download_with_progress(DOWNLOAD_ID, b"abcd", |done, total| {
                progress.push((done, total))
            })
            .await
            .unwrap_err();
        match oversized {
            ClientError::Protocol(error) => assert_eq!(error.code, ErrorCode::InvalidParams),
            other => panic!("expected invalid_params, got {other:?}"),
        }

        let overrun = client
            .resume_download_with_progress(DOWNLOAD_ID, b"", |done, total| {
                progress.push((done, total))
            })
            .await
            .unwrap_err();
        match overrun {
            ClientError::Protocol(error) => {
                assert!(
                    error.message.contains("more download bytes"),
                    "{}",
                    error.message
                );
            }
            other => panic!("expected overrun error, got {other:?}"),
        }

        let early_eof = client
            .resume_download_with_progress(DOWNLOAD_ID, b"", |done, total| {
                progress.push((done, total))
            })
            .await
            .unwrap_err();
        match early_eof {
            ClientError::Protocol(error) => {
                assert!(error.message.contains("ended before"), "{}", error.message);
            }
            other => panic!("expected early eof error, got {other:?}"),
        }
        assert!(progress.is_empty(), "unexpected progress: {progress:?}");
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn large_git_patch_round_trips_across_frames() {
        let (client, server) = scripted_client(|mut server| async move {
            let (id, _) = server.expect_request("git.show").await;
            let mut wire = Vec::new();
            let patch = "+\u{6587}\n".repeat(MAX_FRAME_BYTES / 5 + 1);
            cob_server_protocol::write_git_result(&mut wire, id, json!({"patch":patch})).unwrap();
            server.writer.write_all(&wire).await.unwrap();
        })
        .await;
        let result = client.request("git.show", json!({})).await.unwrap();
        assert_eq!(result["patch"], "+\u{6587}\n".repeat(MAX_FRAME_BYTES / 5 + 1));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn handshake_against_scripted_stream() {
        // Server side: read hello, answer welcome, answer one request, close.
        let (client_side, server_side) = duplex(64 * 1024);
        let server = tokio::spawn(async move {
            let (read_half, mut write_half) = tokio::io::split(server_side);
            let mut reader = BufReader::new(read_half);
            let frame = read_frame_async(&mut reader).await.unwrap().unwrap();
            let hello: ClientMessage = decode(&frame).unwrap();
            assert!(matches!(hello, ClientMessage::Hello { .. }));
            let welcome = ServerMessage::Welcome {
                protocol_version: PROTOCOL_VERSION,
                server_version: "0.2.4".into(),
                platform: cob_server_protocol::PlatformInfo {
                    os: "linux".into(),
                    arch: "x86_64".into(),
                },
                capabilities: vec!["health".into(), "echo".into()],
                heartbeat_interval_ms: 50,
            };
            let mut bytes = encode(&welcome).unwrap();
            bytes.push(b'\n');
            write_half.write_all(&bytes).await.unwrap();
            write_half.flush().await.unwrap();

            loop {
                let frame = match read_frame_async(&mut reader).await {
                    Ok(Some(frame)) => frame,
                    _ => break,
                };
                match decode::<ClientMessage>(&frame).unwrap() {
                    ClientMessage::Request { id, method, params } => {
                        let result = match method.as_str() {
                            "echo" => echo_payload(&params)
                                .map(|payload| serde_json::json!({"payload": payload})),
                            "health" => Ok(serde_json::json!({
                                "status":"ok",
                                "server_version":"0.2.4",
                                "protocol_version":PROTOCOL_VERSION,
                                "platform":{"os":"linux","arch":"x86_64"},
                                "uptime_ms":1
                            })),
                            _ => Err(ProtocolError::new(
                                ErrorCode::UnknownMethod,
                                "unknown method",
                            )),
                        };
                        let reply = match result {
                            Ok(value) => ServerMessage::response_ok(id, value),
                            Err(error) => ServerMessage::response_err(id, error),
                        };
                        let mut bytes = encode(&reply).unwrap();
                        bytes.push(b'\n');
                        write_half.write_all(&bytes).await.unwrap();
                        write_half.flush().await.unwrap();
                    }
                    ClientMessage::Ping { id } => {
                        let mut bytes = encode(&ServerMessage::Pong { id }).unwrap();
                        bytes.push(b'\n');
                        write_half.write_all(&bytes).await.unwrap();
                        write_half.flush().await.unwrap();
                    }
                    ClientMessage::Goodbye => break,
                    _ => {}
                }
            }
        });

        let (client, welcome) = Client::connect(client_side, ClientIdentity::default())
            .await
            .unwrap();
        assert_eq!(welcome.server_version, "0.2.4");
        assert_eq!(welcome.capabilities, vec!["health", "echo"]);
        let health = client.health().await.unwrap();
        assert_eq!(health.status, "ok");
        let echoed = client.echo(serde_json::json!({"k": [1, 2]})).await.unwrap();
        assert_eq!(echoed, serde_json::json!({"k": [1, 2]}));
        client.ping(Duration::from_secs(1)).await.unwrap();
        let unknown = client.request("nope", serde_json::json!({})).await;
        match unknown {
            Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::UnknownMethod),
            other => panic!("expected unknown_method, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }

    fn session_info(session_id: &str) -> SessionInfo {
        SessionInfo {
            session_id: session_id.to_string(),
            label: "bash".to_string(),
            title: "bash".to_string(),
            cwd: Some("/srv".to_string()),
            shell_pid: Some(4242),
            cols: 4,
            rows: 2,
            running: true,
            exit_code: None,
            created_at: 1_700_000_000,
            attached: true,
            last_active_at: 1_700_000_100,
            detached_since: None,
        }
    }

    fn session_frame_data(generation: u64) -> FrameData {
        FrameData {
            cols: 4,
            rows: 2,
            cells: vec![CellData::default(); 8],
            wrapped_rows: vec![false; 2],
            cursor: Default::default(),
            display_offset: 0,
            history_size: 0,
            modes: Default::default(),
            generation,
            hyperlinks: Vec::new(),
            row_timestamps: Vec::new(),
        }
    }

    fn session_frame(cells: &[(usize, char)], generation: u64) -> Frame {
        let mut data = session_frame_data(generation);
        for (index, ch) in cells {
            data.cells[*index].ch = *ch;
        }
        data.into_frame()
    }

    fn sized_session_frame(
        cols: u16,
        rows: u16,
        cells: &[(usize, char)],
        generation: u64,
    ) -> Frame {
        let mut data = FrameData {
            cols,
            rows,
            cells: vec![CellData::default(); usize::from(cols) * usize::from(rows)],
            wrapped_rows: vec![false; usize::from(rows)],
            cursor: Default::default(),
            display_offset: 0,
            history_size: 0,
            modes: Default::default(),
            generation,
            hyperlinks: Vec::new(),
            row_timestamps: Vec::new(),
        };
        for (index, ch) in cells {
            data.cells[*index].ch = *ch;
        }
        data.into_frame()
    }

    fn frame_data(frame: &Frame) -> FrameData {
        FrameData::from_frame(frame)
    }

    fn delta_between(before: &Frame, after: &Frame) -> TerminalFrameDelta {
        TerminalFrameDelta::from(FrameDelta::diff(before, after).expect("same dimensions"))
    }

    fn snapshot_attach_result(
        session_id: &str,
        frame: Frame,
        seq: u64,
        generation: u64,
    ) -> SessionAttachResult {
        SessionAttachResult {
            session: session_info(session_id),
            mode: SessionAttachMode::Snapshot,
            snapshot: Some(TerminalFrame::from(frame)),
            seq,
            generation,
            deltas: Vec::new(),
        }
    }

    fn expect_internal(error: ClientError, needle: &str) {
        match error {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::Internal, "{error:?}");
                assert!(error.message.contains(needle), "{}", error.message);
            }
            other => panic!("expected internal protocol error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn session_rpcs_send_typed_params_and_decode_results() {
        let info = session_info("s-1");
        let server_info = info.clone();
        let palette = TerminalPalette::from(Palette::default());
        let server_palette = palette.clone();
        let (client, server) = scripted_client(move |mut server| {
            let info = server_info.clone();
            let palette = server_palette.clone();
            async move {
                let (id, params) = server.expect_request(METHOD_SESSION_CREATE).await;
                let params: SessionCreateParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.cwd.as_deref(), Some("/srv"));
                assert_eq!(params.label.as_deref(), Some("build"));
                assert_eq!((params.cols, params.rows), (100, 30));
                assert_eq!(params.scrollback, Some(5000));
                server
                    .reply_ok(
                        id,
                        &SessionCreateResult {
                            session: info.clone(),
                        },
                    )
                    .await;

                let (id, params) = server.expect_request(METHOD_SESSION_LIST).await;
                assert_eq!(params, json!({}));
                server
                    .reply_ok(
                        id,
                        &SessionListResult {
                            sessions: vec![info.clone()],
                        },
                    )
                    .await;

                let (id, params) = server.expect_request(METHOD_SESSION_INPUT).await;
                let params: SessionInputParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.session_id, "s-1");
                assert_eq!(params.input, SessionInput::text("hi"));
                server.reply_ok(id, &OperationResult::ok()).await;

                let (id, params) = server.expect_request(METHOD_SESSION_RESIZE).await;
                let params: SessionResizeParams = serde_json::from_value(params).unwrap();
                assert_eq!(
                    (params.session_id.as_str(), params.cols, params.rows),
                    ("s-1", 120, 40)
                );
                server.reply_ok(id, &OperationResult::ok()).await;

                let (id, params) = server.expect_request(METHOD_SESSION_ACK).await;
                let params: SessionAckParams = serde_json::from_value(params).unwrap();
                assert_eq!((params.session_id.as_str(), params.seq), ("s-1", 17));
                server.reply_ok(id, &OperationResult::ok()).await;

                let (id, params) = server.expect_request(METHOD_SESSION_SET_PALETTE).await;
                let params: SessionSetPaletteParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.session_id, "s-1");
                assert_eq!(params.palette, palette);
                server.reply_ok(id, &OperationResult::ok()).await;

                let (id, params) = server.expect_request(METHOD_TERMINAL_SNAPSHOT).await;
                let params: TerminalSnapshotParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.session_id, "s-1");
                server
                    .reply_ok(
                        id,
                        &TerminalSnapshotResult {
                            snapshot: TerminalFrame::from(session_frame(&[(0, 'S')], 7)),
                            seq: 9,
                            generation: 2,
                        },
                    )
                    .await;

                let (id, params) = server.expect_request(METHOD_SESSION_DETACH).await;
                let params: SessionDetachParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.session_id, "s-1");
                server.reply_ok(id, &OperationResult::ok()).await;

                let (id, _) = server.expect_request(METHOD_SESSION_CLOSE).await;
                server
                    .reply_error(
                        id,
                        ProtocolError::new(ErrorCode::NotFound, "no such session"),
                    )
                    .await;

                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let created = client
            .session_create(&SessionCreateParams {
                cwd: Some("/srv".into()),
                label: Some("build".into()),
                cols: 100,
                rows: 30,
                scrollback: Some(5000),
            })
            .await
            .unwrap();
        assert_eq!(created.session, info);
        let list = client.session_list().await.unwrap();
        assert_eq!(list.sessions, vec![info.clone()]);
        assert_eq!(
            client
                .session_input("s-1", SessionInput::text("hi"))
                .await
                .unwrap(),
            OperationResult::ok()
        );
        assert!(client.session_resize("s-1", 120, 40).await.unwrap().ok);
        assert!(client.session_ack("s-1", 17).await.unwrap().ok);
        assert!(client.session_set_palette("s-1", palette).await.unwrap().ok);
        let snapshot = client.terminal_snapshot("s-1").await.unwrap();
        assert_eq!(snapshot.seq, 9);
        assert_eq!(snapshot.generation, 2);
        assert_eq!(
            frame_data(&Frame::from(snapshot.snapshot)),
            frame_data(&session_frame(&[(0, 'S')], 7))
        );
        assert!(client.session_detach("s-1").await.unwrap().ok);
        match client.session_close("s-1").await.unwrap_err() {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::NotFound);
                assert_eq!(error.message, "no such session");
            }
            other => panic!("expected not_found, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn attach_session_snapshot_applies_typed_pushes_in_order() {
        let snapshot = session_frame(&[], 10);
        let after_one = session_frame(&[(0, 'A')], 11);
        let after_two = session_frame(&[(0, 'A'), (5, 'B')], 12);
        let first = delta_between(&snapshot, &after_one);
        let second = delta_between(&after_one, &after_two);
        let result = snapshot_attach_result("s-1", snapshot.clone(), 5, 3);
        let (client, server) = scripted_client(move |mut server| {
            let result = result.clone();
            let first = first.clone();
            let second = second.clone();
            async move {
                let (id, params) = server.expect_request(METHOD_SESSION_ATTACH).await;
                let params: SessionAttachParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.session_id, "s-1");
                assert_eq!(params.last_acked_seq, None);
                assert_eq!(params.generation, None);
                server.reply_ok(id, &result).await;

                // Another session, another topic, an old generation and a
                // duplicate sequence are ignored; delta ordering uses the
                // envelope seq, not the event-log seq.
                server
                    .send_session_delta(
                        90,
                        &TerminalDeltaEnvelope {
                            session_id: "other".into(),
                            generation: 3,
                            seq: 6,
                            delta: first.clone(),
                        },
                    )
                    .await;
                server
                    .send_event(TOPIC_FILES_CHANGED, 91, json!({"workspace_id": "ws"}))
                    .await;
                server
                    .send_session_delta(
                        92,
                        &TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 2,
                            seq: 6,
                            delta: first.clone(),
                        },
                    )
                    .await;
                server
                    .send_session_delta(
                        93,
                        &TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 3,
                            seq: 6,
                            delta: first.clone(),
                        },
                    )
                    .await;
                server
                    .send_session_delta(
                        94,
                        &TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 3,
                            seq: 6,
                            delta: first,
                        },
                    )
                    .await;
                server
                    .send_session_event(
                        95,
                        &SessionEventEnvelope {
                            session_id: "other".into(),
                            event: SessionEventDto::Bell,
                        },
                    )
                    .await;
                server
                    .send_session_event(
                        96,
                        &SessionEventEnvelope {
                            session_id: "s-1".into(),
                            event: SessionEventDto::Bell,
                        },
                    )
                    .await;
                server
                    .send_session_delta(
                        97,
                        &TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 3,
                            seq: 7,
                            delta: second,
                        },
                    )
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut stream = client
            .attach_session(
                &SessionAttachParams {
                    session_id: "s-1".into(),
                    last_acked_seq: None,
                    generation: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(stream.session_id(), "s-1");
        assert_eq!(stream.generation(), 3);
        assert_eq!(stream.seq(), 5);
        assert_eq!(frame_data(stream.frame()), frame_data(&snapshot));
        assert_eq!(
            stream.recv().await.unwrap(),
            SessionUpdate::Delta { seq: 6 }
        );
        assert_eq!(stream.seq(), 6);
        assert_eq!(frame_data(stream.frame()), frame_data(&after_one));
        assert_eq!(
            stream.recv().await.unwrap(),
            SessionUpdate::Event(SessionEventDto::Bell)
        );
        assert_eq!(
            stream.recv().await.unwrap(),
            SessionUpdate::Delta { seq: 7 }
        );
        assert_eq!(stream.seq(), 7);
        assert_eq!(frame_data(stream.frame()), frame_data(&after_two));
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn attach_session_resume_replays_deltas_and_accepts_next_push() {
        let base = session_frame(&[], 20);
        let replayed_one = session_frame(&[(1, 'R')], 21);
        let replayed_two = session_frame(&[(1, 'R'), (2, 'E')], 22);
        let pushed = session_frame(&[(1, 'R'), (2, 'E'), (3, 'S')], 23);
        let result = SessionAttachResult {
            session: session_info("s-1"),
            mode: SessionAttachMode::Resume,
            snapshot: None,
            seq: 8,
            generation: 4,
            deltas: vec![
                TerminalDeltaEnvelope {
                    session_id: "s-1".into(),
                    generation: 4,
                    seq: 7,
                    delta: delta_between(&base, &replayed_one),
                },
                TerminalDeltaEnvelope {
                    session_id: "s-1".into(),
                    generation: 4,
                    seq: 8,
                    delta: delta_between(&replayed_one, &replayed_two),
                },
            ],
        };
        let push = TerminalDeltaEnvelope {
            session_id: "s-1".into(),
            generation: 4,
            seq: 9,
            delta: delta_between(&replayed_two, &pushed),
        };
        let (client, server) = scripted_client(move |mut server| {
            let result = result.clone();
            let push = push.clone();
            async move {
                let (id, params) = server.expect_request(METHOD_SESSION_ATTACH).await;
                let params: SessionAttachParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.session_id, "s-1");
                assert_eq!(params.last_acked_seq, Some(6));
                assert_eq!(params.generation, Some(4));
                server.reply_ok(id, &result).await;
                server.send_session_delta(12, &push).await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut stream = client
            .attach_session(
                &SessionAttachParams {
                    session_id: "s-1".into(),
                    last_acked_seq: Some(6),
                    generation: Some(4),
                },
                Some(base),
            )
            .await
            .unwrap();
        assert_eq!(stream.generation(), 4);
        assert_eq!(stream.seq(), 8);
        assert_eq!(frame_data(stream.frame()), frame_data(&replayed_two));
        assert_eq!(
            stream.recv().await.unwrap(),
            SessionUpdate::Delta { seq: 9 }
        );
        assert_eq!(stream.seq(), 9);
        assert_eq!(frame_data(stream.frame()), frame_data(&pushed));
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn attach_session_rejects_inconsistent_attach_results() {
        let base = session_frame(&[], 30);
        let next = session_frame(&[(0, 'N')], 31);
        let delta = delta_between(&base, &next);
        let unexpected_delta = delta.clone();
        let (client, server) = scripted_client(move |mut server| {
            let delta = delta.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server
                    .reply_ok(
                        id,
                        &SessionAttachResult {
                            session: session_info("s-1"),
                            mode: SessionAttachMode::Resume,
                            snapshot: None,
                            seq: 5,
                            generation: 4,
                            deltas: Vec::new(),
                        },
                    )
                    .await;

                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server
                    .reply_ok(
                        id,
                        &SessionAttachResult {
                            session: session_info("s-1"),
                            mode: SessionAttachMode::Resume,
                            snapshot: None,
                            seq: 8,
                            generation: 4,
                            deltas: vec![TerminalDeltaEnvelope {
                                session_id: "s-1".into(),
                                generation: 4,
                                seq: 6,
                                delta: delta.clone(),
                            }],
                        },
                    )
                    .await;

                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server
                    .reply_ok(
                        id,
                        &SessionAttachResult {
                            session: session_info("s-1"),
                            mode: SessionAttachMode::Resume,
                            snapshot: None,
                            seq: 7,
                            generation: 4,
                            deltas: vec![TerminalDeltaEnvelope {
                                session_id: "s-1".into(),
                                generation: 4,
                                seq: 7,
                                delta,
                            }],
                        },
                    )
                    .await;

                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server
                    .reply_ok(
                        id,
                        &SessionAttachResult {
                            session: session_info("s-1"),
                            mode: SessionAttachMode::Snapshot,
                            snapshot: None,
                            seq: 1,
                            generation: 4,
                            deltas: Vec::new(),
                        },
                    )
                    .await;

                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server
                    .reply_ok(
                        id,
                        &SessionAttachResult {
                            session: session_info("s-1"),
                            mode: SessionAttachMode::Snapshot,
                            snapshot: Some(TerminalFrame::from(session_frame(&[], 30))),
                            seq: 1,
                            generation: 4,
                            deltas: vec![TerminalDeltaEnvelope {
                                session_id: "s-1".into(),
                                generation: 4,
                                seq: 2,
                                delta: unexpected_delta,
                            }],
                        },
                    )
                    .await;

                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let resume = SessionAttachParams {
            session_id: "s-1".into(),
            last_acked_seq: Some(5),
            generation: Some(4),
        };
        match client.attach_session(&resume, None).await.unwrap_err() {
            ClientError::Protocol(error) => assert_eq!(error.code, ErrorCode::InvalidParams),
            other => panic!("expected invalid_params, got {other:?}"),
        }
        expect_internal(
            client
                .attach_session(&resume, Some(base.clone()))
                .await
                .unwrap_err(),
            "replayed through seq 6",
        );
        expect_internal(
            client
                .attach_session(&resume, Some(base))
                .await
                .unwrap_err(),
            "expected sequence 6",
        );
        expect_internal(
            client.attach_session(&resume, None).await.unwrap_err(),
            "carried no snapshot",
        );
        expect_internal(
            client.attach_session(&resume, None).await.unwrap_err(),
            "unexpected deltas",
        );
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn attached_session_rejects_sequence_gap() {
        let snapshot = session_frame(&[], 1);
        let next = session_frame(&[(0, 'X')], 2);
        let delta = delta_between(&snapshot, &next);
        let result = snapshot_attach_result("s-1", snapshot.clone(), 1, 5);
        let (client, server) = scripted_client(move |mut server| {
            let result = result.clone();
            let delta = delta.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server.reply_ok(id, &result).await;
                server
                    .send_session_delta(
                        50,
                        &TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 5,
                            seq: 3,
                            delta,
                        },
                    )
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut stream = client
            .attach_session(
                &SessionAttachParams {
                    session_id: "s-1".into(),
                    last_acked_seq: None,
                    generation: None,
                },
                None,
            )
            .await
            .unwrap();
        expect_internal(
            stream.recv().await.unwrap_err(),
            "seq 3 skips expected seq 2",
        );
        assert_eq!(stream.seq(), 1);
        assert_eq!(frame_data(stream.frame()), frame_data(&snapshot));
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn attached_session_rejects_newer_generation() {
        let snapshot = session_frame(&[], 1);
        let next = session_frame(&[(0, 'X')], 2);
        let delta = delta_between(&snapshot, &next);
        let result = snapshot_attach_result("s-1", snapshot, 1, 5);
        let (client, server) = scripted_client(move |mut server| {
            let result = result.clone();
            let delta = delta.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server.reply_ok(id, &result).await;
                server
                    .send_session_delta(
                        50,
                        &TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 6,
                            seq: 2,
                            delta,
                        },
                    )
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut stream = client
            .attach_session(
                &SessionAttachParams {
                    session_id: "s-1".into(),
                    last_acked_seq: None,
                    generation: None,
                },
                None,
            )
            .await
            .unwrap();
        expect_internal(
            stream.recv().await.unwrap_err(),
            "newer than attached generation",
        );
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn attached_session_resyncs_mirror_on_pushed_snapshot() {
        let initial = session_frame(&[], 1);
        let resized = sized_session_frame(6, 2, &[(0, 'R'), (11, 'Z')], 2);
        let after_resize = sized_session_frame(6, 2, &[(0, 'R'), (5, 'D'), (11, 'Z')], 3);
        let delta = delta_between(&resized, &after_resize);
        let attach = snapshot_attach_result("s-1", initial.clone(), 3, 1);
        let snapshot = TerminalSnapshotEnvelope {
            session_id: "s-1".into(),
            generation: 2,
            seq: 5,
            snapshot: TerminalFrame::from(resized.clone()),
        };
        let (client, server) = scripted_client(move |mut server| {
            let attach = attach.clone();
            let snapshot = snapshot.clone();
            let delta = delta.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server.reply_ok(id, &attach).await;
                server.send_session_snapshot(100, &snapshot).await;
                server
                    .send_session_delta(
                        101,
                        &TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 2,
                            seq: 6,
                            delta,
                        },
                    )
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut stream = client
            .attach_session(
                &SessionAttachParams {
                    session_id: "s-1".into(),
                    last_acked_seq: None,
                    generation: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!((stream.generation(), stream.seq()), (1, 3));
        assert_eq!(frame_data(stream.frame()), frame_data(&initial));
        assert_eq!(
            stream.recv().await.unwrap(),
            SessionUpdate::Snapshot {
                generation: 2,
                seq: 5,
            }
        );
        assert_eq!((stream.generation(), stream.seq()), (2, 5));
        assert_eq!(frame_data(stream.frame()), frame_data(&resized));
        assert_eq!(
            stream.recv().await.unwrap(),
            SessionUpdate::Delta { seq: 6 }
        );
        assert_eq!((stream.generation(), stream.seq()), (2, 6));
        assert_eq!(frame_data(stream.frame()), frame_data(&after_resize));
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn attached_session_ignores_stale_snapshots() {
        let initial = session_frame(&[(0, 'I')], 1);
        let after = session_frame(&[(0, 'I'), (1, 'A')], 2);
        let delta = delta_between(&initial, &after);
        let attach = snapshot_attach_result("s-1", initial.clone(), 3, 1);
        let (client, server) = scripted_client(move |mut server| {
            let attach = attach.clone();
            let delta = delta.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server.reply_ok(id, &attach).await;
                for (event_seq, generation, seq, cells) in [
                    (110, 0, 9, vec![(0, 'O')]),
                    (111, 1, 3, vec![(0, 'S')]),
                    (112, 1, 2, vec![(0, 'T')]),
                ] {
                    server
                        .send_session_snapshot(
                            event_seq,
                            &TerminalSnapshotEnvelope {
                                session_id: "s-1".into(),
                                generation,
                                seq,
                                snapshot: TerminalFrame::from(session_frame(&cells, 7)),
                            },
                        )
                        .await;
                }
                server
                    .send_session_event(
                        113,
                        &SessionEventEnvelope {
                            session_id: "s-1".into(),
                            event: SessionEventDto::Bell,
                        },
                    )
                    .await;
                server
                    .send_session_delta(
                        114,
                        &TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 1,
                            seq: 4,
                            delta,
                        },
                    )
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut stream = client
            .attach_session(
                &SessionAttachParams {
                    session_id: "s-1".into(),
                    last_acked_seq: None,
                    generation: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            stream.recv().await.unwrap(),
            SessionUpdate::Event(SessionEventDto::Bell)
        );
        assert_eq!((stream.generation(), stream.seq()), (1, 3));
        assert_eq!(frame_data(stream.frame()), frame_data(&initial));
        assert_eq!(
            stream.recv().await.unwrap(),
            SessionUpdate::Delta { seq: 4 }
        );
        assert_eq!((stream.generation(), stream.seq()), (1, 4));
        assert_eq!(frame_data(stream.frame()), frame_data(&after));
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn attached_session_resyncs_with_same_generation_snapshot_at_higher_seq() {
        let initial = session_frame(&[(0, 'I')], 1);
        let resynced = session_frame(&[(0, 'I'), (1, 'R')], 2);
        let after = session_frame(&[(0, 'I'), (1, 'R'), (2, 'A')], 3);
        let delta = delta_between(&resynced, &after);
        let attach = snapshot_attach_result("s-1", initial.clone(), 3, 1);
        let snapshot = TerminalSnapshotEnvelope {
            session_id: "s-1".into(),
            generation: 1,
            seq: 5,
            snapshot: TerminalFrame::from(resynced.clone()),
        };
        let (client, server) = scripted_client(move |mut server| {
            let attach = attach.clone();
            let snapshot = snapshot.clone();
            let delta = delta.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server.reply_ok(id, &attach).await;
                server.send_session_snapshot(120, &snapshot).await;
                server
                    .send_session_delta(
                        121,
                        &TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 1,
                            seq: 6,
                            delta,
                        },
                    )
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut stream = client
            .attach_session(
                &SessionAttachParams {
                    session_id: "s-1".into(),
                    last_acked_seq: None,
                    generation: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            stream.recv().await.unwrap(),
            SessionUpdate::Snapshot {
                generation: 1,
                seq: 5,
            }
        );
        assert_eq!((stream.generation(), stream.seq()), (1, 5));
        assert_eq!(frame_data(stream.frame()), frame_data(&resynced));
        assert_eq!(
            stream.recv().await.unwrap(),
            SessionUpdate::Delta { seq: 6 }
        );
        assert_eq!(frame_data(stream.frame()), frame_data(&after));
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn attached_session_ignores_snapshot_for_other_session() {
        let initial = session_frame(&[], 1);
        let after = session_frame(&[(0, 'A')], 2);
        let delta = delta_between(&initial, &after);
        let attach = snapshot_attach_result("s-1", initial.clone(), 3, 1);
        let (client, server) = scripted_client(move |mut server| {
            let attach = attach.clone();
            let delta = delta.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server.reply_ok(id, &attach).await;
                server
                    .send_session_snapshot(
                        130,
                        &TerminalSnapshotEnvelope {
                            session_id: "other".into(),
                            generation: 5,
                            seq: 20,
                            snapshot: TerminalFrame::from(session_frame(&[(0, 'O')], 9)),
                        },
                    )
                    .await;
                server
                    .send_session_delta(
                        131,
                        &TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 1,
                            seq: 4,
                            delta,
                        },
                    )
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut stream = client
            .attach_session(
                &SessionAttachParams {
                    session_id: "s-1".into(),
                    last_acked_seq: None,
                    generation: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            stream.recv().await.unwrap(),
            SessionUpdate::Delta { seq: 4 }
        );
        assert_eq!((stream.generation(), stream.seq()), (1, 4));
        assert_eq!(frame_data(stream.frame()), frame_data(&after));
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn attached_session_reports_malformed_snapshot_payload() {
        let attach = snapshot_attach_result("s-1", session_frame(&[], 1), 1, 5);
        let (client, server) = scripted_client(move |mut server| {
            let attach = attach.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server.reply_ok(id, &attach).await;
                server
                    .send_event(TOPIC_TERMINAL_SNAPSHOT, 140, json!({"not": "an envelope"}))
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut stream = client
            .attach_session(
                &SessionAttachParams {
                    session_id: "s-1".into(),
                    last_acked_seq: None,
                    generation: None,
                },
                None,
            )
            .await
            .unwrap();
        match stream.recv().await.unwrap_err() {
            ClientError::Malformed(message) => {
                assert!(message.contains("terminal.snapshot"), "{message}");
            }
            other => panic!("expected malformed snapshot payload, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn attached_session_reports_malformed_push_payload() {
        let result = snapshot_attach_result("s-1", session_frame(&[], 1), 1, 5);
        let (client, server) = scripted_client(move |mut server| {
            let result = result.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server.reply_ok(id, &result).await;
                server
                    .send_event(TOPIC_TERMINAL_DELTA, 70, json!({"not": "an envelope"}))
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut stream = client
            .attach_session(
                &SessionAttachParams {
                    session_id: "s-1".into(),
                    last_acked_seq: None,
                    generation: None,
                },
                None,
            )
            .await
            .unwrap();
        match stream.recv().await.unwrap_err() {
            ClientError::Malformed(message) => {
                assert!(message.contains("terminal.delta"), "{message}");
            }
            other => panic!("expected malformed payload, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn attached_session_recv_ends_when_connection_closes() {
        let result = snapshot_attach_result("s-1", session_frame(&[], 1), 1, 5);
        let (client, server) = scripted_client(move |mut server| {
            let result = result.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
                server.reply_ok(id, &result).await;
            }
        })
        .await;

        let mut stream = client
            .attach_session(
                &SessionAttachParams {
                    session_id: "s-1".into(),
                    last_acked_seq: None,
                    generation: None,
                },
                None,
            )
            .await
            .unwrap();
        match stream.recv().await.unwrap_err() {
            ClientError::Closed => {}
            other => panic!("expected closed stream, got {other:?}"),
        }
        server.await.unwrap();
        client.close().await;
    }

    #[test]
    fn attached_session_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<AttachedSession>();
    }

    fn agent_snapshot(session_id: &str, seq: u64, status: AgentStatusDto) -> AgentSnapshot {
        AgentSnapshot {
            session_id: session_id.to_string(),
            seq,
            status,
            agent: Some(AgentIdentity {
                id: "claude".into(),
                name: Some("Claude Code".into()),
                version: Some("2.1.0".into()),
            }),
            title: Some("fix tests".into()),
            task: Some("run cargo test".into()),
            cwd: Some("/srv/app".into()),
            exit_code: None,
            running: true,
            finished_unread: false,
            pending: Vec::new(),
            program_status: vec![ProgramStatusRecord {
                id: String::new(),
                state: ProgramStateDto::Working,
                kind: None,
                progress: Some(40),
                app: Some("claude".into()),
                title: Some("Root task".into()),
                msg: Some("Working".into()),
            }],
        }
    }

    fn pending_interaction(id: &str, created_seq: u64) -> PendingInteraction {
        PendingInteraction {
            id: id.to_string(),
            kind: "permission".into(),
            prompt: "Allow edit?".into(),
            created_seq,
        }
    }

    fn agent_envelope(snapshot: &AgentSnapshot) -> AgentChangedEnvelope {
        AgentChangedEnvelope {
            session_id: snapshot.session_id.clone(),
            seq: snapshot.seq,
            snapshot: snapshot.clone(),
        }
    }

    #[tokio::test]
    async fn agent_rpcs_send_typed_params_and_decode_results() {
        let baseline = agent_snapshot("s-1", 4, AgentStatusDto::Blocked);
        let server_baseline = baseline.clone();
        let (client, server) = scripted_client(move |mut server| {
            let baseline = server_baseline.clone();
            async move {
                let (id, params) = server.expect_request(METHOD_AGENT_LIST).await;
                assert_eq!(params, json!({}));
                server
                    .reply_ok(
                        id,
                        &AgentListResult {
                            agents: vec![baseline.clone()],
                        },
                    )
                    .await;

                let (id, params) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
                assert_eq!(params, json!({"session_id": "s-1"}));
                server.reply_ok(id, &baseline).await;

                let (id, params) = server.expect_request(METHOD_AGENT_RESPOND).await;
                assert_eq!(
                    params,
                    json!({
                        "session_id": "s-1",
                        "interaction_id": "p-1",
                        "input": {"kind": "text", "text": "always"}
                    })
                );
                let resolved = AgentSnapshot {
                    pending: Vec::new(),
                    seq: 5,
                    status: AgentStatusDto::Working,
                    ..baseline.clone()
                };
                server
                    .reply_ok(
                        id,
                        &AgentRespondResult {
                            snapshot: resolved.clone(),
                        },
                    )
                    .await;

                let (id, _) = server.expect_request(METHOD_AGENT_RESPOND).await;
                server
                    .reply_error(
                        id,
                        ProtocolError::new(ErrorCode::NotFound, "interaction not found: p-2"),
                    )
                    .await;

                let (id, _) = server.expect_request(METHOD_AGENT_RESPOND).await;
                server
                    .reply_error(
                        id,
                        ProtocolError::new(ErrorCode::InvalidParams, "unknown input kind"),
                    )
                    .await;

                let (id, params) = server.expect_request(METHOD_AGENT_SEEN).await;
                assert_eq!(params, json!({"session_id": "s-1"}));
                server.reply_ok(id, &OperationResult::ok()).await;

                let (id, params) = server.expect_request(METHOD_AGENT_SEEN).await;
                assert_eq!(params, json!({"session_id": "missing"}));
                server
                    .reply_error(
                        id,
                        ProtocolError::new(ErrorCode::NotFound, "session not found: missing"),
                    )
                    .await;

                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let list = client.agent_list().await.unwrap();
        assert_eq!(list.agents, vec![baseline.clone()]);
        let snapshot = client.agent_snapshot("s-1").await.unwrap();
        assert_eq!(snapshot, baseline);
        let responded = client
            .agent_respond("s-1", "p-1", SessionInput::text("always"))
            .await
            .unwrap();
        assert_eq!(responded.snapshot.seq, 5);
        assert_eq!(responded.snapshot.status, AgentStatusDto::Working);
        assert!(responded.snapshot.pending.is_empty());
        match client
            .agent_respond("s-1", "p-2", SessionInput::text("always"))
            .await
            .unwrap_err()
        {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::NotFound);
                assert_eq!(error.message, "interaction not found: p-2");
            }
            other => panic!("expected not_found, got {other:?}"),
        }
        match client
            .agent_respond("s-1", "p-1", SessionInput::text("always"))
            .await
            .unwrap_err()
        {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::InvalidParams);
                assert_eq!(error.message, "unknown input kind");
            }
            other => panic!("expected invalid_params, got {other:?}"),
        }
        client.agent_seen("s-1").await.unwrap();
        match client.agent_seen("missing").await.unwrap_err() {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::NotFound);
                assert_eq!(error.message, "session not found: missing");
            }
            other => panic!("expected not_found, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn watch_agent_starts_from_snapshot_and_keeps_followup_push() {
        let baseline = agent_snapshot("s-1", 5, AgentStatusDto::Blocked);
        let pushed = AgentSnapshot {
            pending: vec![pending_interaction("p-1", 6)],
            seq: 6,
            status: AgentStatusDto::Waiting,
            ..baseline.clone()
        };
        let server_baseline = baseline.clone();
        let server_pushed = pushed.clone();
        let (client, server) = scripted_client(move |mut server| {
            let baseline = server_baseline.clone();
            let pushed = server_pushed.clone();
            async move {
                let (id, params) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
                assert_eq!(params, json!({"session_id": "s-1"}));
                server.reply_ok(id, &baseline).await;
                // Sent immediately after the response: the receiver must have
                // been registered before the request.
                server
                    .send_agent_changed(80, &agent_envelope(&pushed))
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut watch = client.watch_agent("s-1").await.unwrap();
        assert_eq!(watch.session_id(), "s-1");
        assert_eq!(watch.snapshot(), &baseline);
        let update = watch.recv().await.unwrap();
        assert_eq!(update, pushed);
        assert_eq!(watch.snapshot(), &pushed);
        assert_eq!(watch.snapshot().program_status.len(), 1);
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn agent_snapshot_and_push_preserve_program_status_records() {
        let mut baseline = agent_snapshot("s-1", 1, AgentStatusDto::Blocked);
        baseline.program_status = vec![
            ProgramStatusRecord {
                id: String::new(),
                state: ProgramStateDto::Blocked,
                kind: Some("permission".into()),
                progress: None,
                app: Some("claude".into()),
                title: None,
                msg: Some("Allow edit?".into()),
            },
            ProgramStatusRecord {
                id: "task/child".into(),
                state: ProgramStateDto::Working,
                kind: None,
                progress: Some(60),
                app: None,
                title: Some("Nested".into()),
                msg: None,
            },
        ];
        let pushed = AgentSnapshot {
            seq: 2,
            status: AgentStatusDto::Working,
            program_status: vec![ProgramStatusRecord {
                id: "task/child".into(),
                state: ProgramStateDto::Done,
                kind: None,
                progress: None,
                app: None,
                title: Some("Nested".into()),
                msg: Some("Finished".into()),
            }],
            ..baseline.clone()
        };
        let server_baseline = baseline.clone();
        let server_pushed = pushed.clone();
        let (client, server) = scripted_client(move |mut server| {
            let baseline = server_baseline.clone();
            let pushed = server_pushed.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
                server.reply_ok(id, &baseline).await;
                server
                    .send_agent_changed(40, &agent_envelope(&pushed))
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut watch = client.watch_agent("s-1").await.unwrap();
        assert_eq!(watch.snapshot().program_status, baseline.program_status);
        assert_eq!(watch.snapshot().program_status[0].id, "");
        assert_eq!(
            watch.snapshot().program_status[1].progress,
            Some(60),
            "progress is preserved"
        );
        let update = watch.recv().await.unwrap();
        assert_eq!(update, pushed);
        assert_eq!(update.program_status.len(), 1);
        assert_eq!(update.program_status[0].state, ProgramStateDto::Done);
        assert_eq!(update.program_status[0].msg.as_deref(), Some("Finished"));
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn watch_agent_ignores_other_topics_sessions_and_stale_seq() {
        let baseline = agent_snapshot("s-1", 4, AgentStatusDto::Idle);
        let other_session = agent_snapshot("other", 100, AgentStatusDto::Exited);
        let stale = AgentSnapshot {
            seq: 4,
            status: AgentStatusDto::Error,
            ..baseline.clone()
        };
        let gap = AgentSnapshot {
            pending: vec![pending_interaction("p-2", 8)],
            seq: 8,
            status: AgentStatusDto::Blocked,
            ..baseline.clone()
        };
        let duplicate = AgentSnapshot {
            seq: 8,
            status: AgentStatusDto::Idle,
            ..baseline.clone()
        };
        let behind = AgentSnapshot {
            seq: 7,
            status: AgentStatusDto::Idle,
            ..baseline.clone()
        };
        let next = AgentSnapshot {
            pending: Vec::new(),
            seq: 11,
            status: AgentStatusDto::Working,
            ..baseline.clone()
        };
        let server_baseline = baseline.clone();
        let server_other = AgentChangedEnvelope {
            session_id: other_session.session_id.clone(),
            seq: other_session.seq,
            snapshot: other_session,
        };
        let (client, server) = scripted_client(move |mut server| {
            let baseline = server_baseline.clone();
            let other = server_other.clone();
            let stale = stale.clone();
            let gap = gap.clone();
            let duplicate = duplicate.clone();
            let behind = behind.clone();
            let next = next.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
                server.reply_ok(id, &baseline).await;
                server
                    .send_event(TOPIC_FILES_CHANGED, 90, json!({"workspace_id": "ws"}))
                    .await;
                server.send_agent_changed(91, &other).await;
                server.send_agent_changed(92, &agent_envelope(&stale)).await;
                let mut older = agent_envelope(&stale);
                older.seq = 3;
                older.snapshot.seq = 3;
                server.send_agent_changed(93, &older).await;
                server.send_agent_changed(94, &agent_envelope(&gap)).await;
                server
                    .send_agent_changed(95, &agent_envelope(&duplicate))
                    .await;
                server
                    .send_agent_changed(96, &agent_envelope(&behind))
                    .await;
                server.send_agent_changed(97, &agent_envelope(&next)).await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut watch = client.watch_agent("s-1").await.unwrap();
        assert_eq!(watch.snapshot(), &baseline);
        // Seq 8 skips over 5..7, which is accepted as a complete snapshot.
        let update = watch.recv().await.unwrap();
        assert_eq!(update.seq, 8);
        assert_eq!(update.status, AgentStatusDto::Blocked);
        assert_eq!(update.pending, vec![pending_interaction("p-2", 8)]);
        assert_eq!(watch.snapshot(), &update);
        let update = watch.recv().await.unwrap();
        assert_eq!(update.seq, 11);
        assert_eq!(update.status, AgentStatusDto::Working);
        assert!(update.pending.is_empty());
        assert_eq!(watch.snapshot(), &update);
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn watch_agent_reports_malformed_changed_payload() {
        let baseline = agent_snapshot("s-1", 1, AgentStatusDto::Starting);
        let (client, server) = scripted_client(move |mut server| {
            let baseline = baseline.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
                server.reply_ok(id, &baseline).await;
                server
                    .send_event(TOPIC_AGENT_CHANGED, 10, json!({"not": "an envelope"}))
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut watch = client.watch_agent("s-1").await.unwrap();
        match watch.recv().await.unwrap_err() {
            ClientError::Malformed(message) => {
                assert!(message.contains("agent.changed"), "{message}");
            }
            other => panic!("expected malformed agent.changed payload, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn watch_agent_rejects_inconsistent_envelopes() {
        let baseline = agent_snapshot("s-1", 3, AgentStatusDto::Idle);
        let wrong_session = agent_snapshot("other", 5, AgentStatusDto::Working);
        let mismatched_seq = AgentSnapshot {
            seq: 6,
            status: AgentStatusDto::Working,
            ..baseline.clone()
        };
        let server_baseline = baseline.clone();
        let server_wrong_session = wrong_session.clone();
        let server_mismatched_seq = mismatched_seq.clone();
        let (client, server) = scripted_client(move |mut server| {
            let baseline = server_baseline.clone();
            let wrong_session = server_wrong_session.clone();
            let mismatched_seq = server_mismatched_seq.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
                server.reply_ok(id, &baseline).await;
                server
                    .send_agent_changed(
                        20,
                        &AgentChangedEnvelope {
                            session_id: "s-1".into(),
                            seq: 5,
                            snapshot: wrong_session,
                        },
                    )
                    .await;
                server
                    .send_agent_changed(
                        21,
                        &AgentChangedEnvelope {
                            session_id: "s-1".into(),
                            seq: 7,
                            snapshot: mismatched_seq,
                        },
                    )
                    .await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let mut watch = client.watch_agent("s-1").await.unwrap();
        match watch.recv().await.unwrap_err() {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::Internal);
                assert!(error.message.contains("belongs to session"), "{error:?}");
            }
            other => panic!("expected session mismatch violation, got {other:?}"),
        }
        match watch.recv().await.unwrap_err() {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::Internal);
                assert!(error.message.contains("snapshot seq"), "{error:?}");
            }
            other => panic!("expected seq mismatch violation, got {other:?}"),
        }
        assert_eq!(watch.snapshot(), &baseline);
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn watch_agent_rejects_baseline_for_other_session() {
        let baseline = agent_snapshot("other", 2, AgentStatusDto::Idle);
        let (client, server) = scripted_client(move |mut server| {
            let baseline = baseline.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
                server.reply_ok(id, &baseline).await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        match client.watch_agent("s-1").await.unwrap_err() {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::Internal);
                assert!(error.message.contains("agent.snapshot"), "{error:?}");
            }
            other => panic!("expected baseline session violation, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn watch_agent_recv_ends_when_connection_closes() {
        let baseline = agent_snapshot("s-1", 1, AgentStatusDto::Idle);
        let (client, server) = scripted_client(move |mut server| {
            let baseline = baseline.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
                server.reply_ok(id, &baseline).await;
            }
        })
        .await;

        let mut watch = client.watch_agent("s-1").await.unwrap();
        match watch.recv().await.unwrap_err() {
            ClientError::Closed => {}
            other => panic!("expected closed stream, got {other:?}"),
        }
        server.await.unwrap();
        client.close().await;
    }

    #[tokio::test]
    async fn watch_agent_reconnect_uses_fresh_baseline_with_pending() {
        let initial = agent_snapshot("s-1", 2, AgentStatusDto::Working);
        let server_initial = initial.clone();
        let (client, server) = scripted_client(move |mut server| {
            let initial = server_initial.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
                server.reply_ok(id, &initial).await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;
        let watch = client.watch_agent("s-1").await.unwrap();
        assert!(watch.snapshot().pending.is_empty());
        client.close().await;
        server.await.unwrap();

        let reconnected = AgentSnapshot {
            pending: vec![pending_interaction("p-9", 7)],
            seq: 7,
            status: AgentStatusDto::Blocked,
            ..initial
        };
        let server_reconnected = reconnected.clone();
        let (client, server) = scripted_client(move |mut server| {
            let reconnected = server_reconnected.clone();
            async move {
                let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
                server.reply_ok(id, &reconnected).await;
                let methods = server.drain_until_goodbye().await;
                assert!(methods.is_empty(), "unexpected requests: {methods:?}");
            }
        })
        .await;

        let watch = client.watch_agent("s-1").await.unwrap();
        assert_eq!(watch.snapshot(), &reconnected);
        assert_eq!(
            watch.snapshot().pending,
            vec![pending_interaction("p-9", 7)]
        );
        client.close().await;
        server.await.unwrap();
    }

    #[test]
    fn agent_watch_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<AgentWatch>();
    }

    #[tokio::test]
    async fn host_typed_api_round_trips_and_passes_errors() {
        let (client, server) = scripted_client(|mut server| async move {
            let (id, params) = server.expect_request(METHOD_HOST_INFO).await;
            assert_eq!(params, json!({}));
            server
                .reply_ok(
                    id,
                    &HostInfoResult {
                        home: "/home/dev".into(),
                    },
                )
                .await;

            let (id, params) = server.expect_request(METHOD_HOST_LIST_DIRS).await;
            assert_eq!(params, json!({"path": "/home/dev"}));
            server
                .reply_ok(
                    id,
                    &HostListDirsResult {
                        path: "/home/dev".into(),
                        dirs: vec![HostDirEntry {
                            name: "src".into(),
                            path: "/home/dev/src".into(),
                        }],
                    },
                )
                .await;

            let (id, params) = server.expect_request(METHOD_HOST_CANONICAL_DIR).await;
            assert_eq!(params, json!({"path": "/home/dev/link"}));
            server
                .reply_ok(
                    id,
                    &HostDirResult {
                        path: "/home/dev/real".into(),
                    },
                )
                .await;

            let (id, params) = server.expect_request(METHOD_HOST_CANONICAL_DIR).await;
            assert_eq!(params, json!({"path": "/missing"}));
            server
                .reply_error(
                    id,
                    ProtocolError::new(ErrorCode::NotFound, "not found: /missing"),
                )
                .await;

            let (id, params) = server.expect_request(METHOD_HOST_LIST_DIRS).await;
            assert_eq!(params, json!({"path": "/home/dev/file.txt"}));
            server
                .reply_error(
                    id,
                    ProtocolError::new(
                        ErrorCode::NotADirectory,
                        "not a directory: /home/dev/file.txt",
                    ),
                )
                .await;
        })
        .await;

        let info = client.host_info().await.unwrap();
        assert_eq!(info.home, "/home/dev");
        let listing = client.host_list_dirs("/home/dev").await.unwrap();
        assert_eq!(listing.path, "/home/dev");
        assert_eq!(
            listing.dirs,
            vec![HostDirEntry {
                name: "src".into(),
                path: "/home/dev/src".into(),
            }]
        );
        let canonical = client.host_canonical_dir("/home/dev/link").await.unwrap();
        assert_eq!(canonical.path, "/home/dev/real");
        match client.host_canonical_dir("/missing").await.unwrap_err() {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::NotFound);
                assert_eq!(error.message, "not found: /missing");
            }
            other => panic!("expected not_found, got {other:?}"),
        }
        match client
            .host_list_dirs("/home/dev/file.txt")
            .await
            .unwrap_err()
        {
            ClientError::Protocol(error) => assert_eq!(error.code, ErrorCode::NotADirectory),
            other => panic!("expected not_a_directory, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn host_typed_api_reports_malformed_results() {
        let (client, server) = scripted_client(|mut server| async move {
            let (id, _) = server.expect_request(METHOD_HOST_INFO).await;
            server.reply_ok(id, &json!({"home": 5})).await;

            let (id, _) = server.expect_request(METHOD_HOST_LIST_DIRS).await;
            server.reply_ok(id, &json!({"path": "/srv"})).await;

            let (id, _) = server.expect_request(METHOD_HOST_CANONICAL_DIR).await;
            server.reply_ok(id, &json!({"path": null})).await;
        })
        .await;

        let cases = [
            (client.host_info().await.unwrap_err(), METHOD_HOST_INFO),
            (
                client.host_list_dirs("/srv").await.unwrap_err(),
                METHOD_HOST_LIST_DIRS,
            ),
            (
                client.host_canonical_dir("/srv").await.unwrap_err(),
                METHOD_HOST_CANONICAL_DIR,
            ),
        ];
        for (error, method) in cases {
            match error {
                ClientError::Malformed(message) => {
                    assert!(message.contains(method), "{message}");
                }
                other => panic!("expected malformed {method} result, got {other:?}"),
            }
        }
        client.close().await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn agent_discover_round_trips_and_surfaces_errors_and_malformed_results() {
        let result = AgentDiscoveryResult {
            agents: vec![
                AgentDiscoveryEntry {
                    id: "claude".into(),
                    installed: true,
                    path: Some("/usr/local/bin/claude".into()),
                    version: Some("2.1.0".into()),
                    health: AgentHealthDto::Ok,
                },
                AgentDiscoveryEntry {
                    id: "codex".into(),
                    installed: false,
                    path: None,
                    version: None,
                    health: AgentHealthDto::Missing,
                },
            ],
        };
        let expected = result.clone();
        let (client, server) = scripted_client(move |mut server| async move {
            let (id, params) = server.expect_request(METHOD_AGENT_DISCOVER).await;
            assert_eq!(params, json!({}));
            server.reply_ok(id, &result).await;

            let (id, params) = server.expect_request(METHOD_AGENT_DISCOVER).await;
            assert_eq!(params, json!({"for_chat": true}));
            server.reply_ok(id, &result).await;

            let (id, params) = server.expect_request(METHOD_AGENT_DISCOVER).await;
            assert_eq!(params, json!({}));
            server
                .reply_error(
                    id,
                    ProtocolError::new(ErrorCode::PermissionDenied, "discovery denied"),
                )
                .await;

            let (id, params) = server.expect_request(METHOD_AGENT_DISCOVER).await;
            assert_eq!(params, json!({}));
            server
                .reply_ok(
                    id,
                    &json!({"agents": [{"id": "claude", "installed": true}]}),
                )
                .await;
        })
        .await;

        let discovered = client.agent_discover().await.unwrap();
        assert_eq!(discovered, expected);
        assert_eq!(client.agent_discover_for_chat().await.unwrap(), expected);
        assert_eq!(discovered.agents[1].path, None);
        assert_eq!(discovered.agents[1].version, None);
        match client.agent_discover().await.unwrap_err() {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::PermissionDenied);
                assert_eq!(error.message, "discovery denied");
            }
            other => panic!("expected permission_denied, got {other:?}"),
        }
        match client.agent_discover().await.unwrap_err() {
            ClientError::Malformed(message) => {
                assert!(message.contains(METHOD_AGENT_DISCOVER), "{message}");
            }
            other => panic!("expected malformed agent.discover result, got {other:?}"),
        }
        client.close().await;
        server.await.unwrap();
    }
}
