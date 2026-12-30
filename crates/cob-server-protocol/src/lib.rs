//! Wire protocol between the CobDeck desktop client and `cobdeck-server`.
//!
//! The protocol is versioned independently from the product version. Version 1
//! uses newline-delimited JSON (one compact JSON object per line, UTF-8) over
//! the server's stdio transport. JSON keeps the skeleton inspectable with any
//! terminal; a later protocol version may switch framing or encoding without
//! changing the message model.
//!
//! Message classes:
//!
//! - control: [`ClientMessage::Hello`], [`ServerMessage::Welcome`],
//!   [`ClientMessage::Cancel`], [`ClientMessage::Ping`],
//!   [`ClientMessage::Pong`], [`ClientMessage::Goodbye`] and
//!   [`ServerMessage::Error`];
//! - RPC: [`ClientMessage::Request`] / [`ServerMessage::Response`];
//! - events: [`ServerMessage::Event`] (reserved for subscriptions).

use std::fmt;
use std::io::{self, BufRead, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod agent;
mod chat;
mod host;
mod review;
mod runtime;
pub use runtime::*;
mod session;
mod tree;
pub use agent::*;
pub use chat::*;
pub use host::*;
pub use review::*;
pub use session::*;
pub use tree::*;

/// Highest protocol version understood by this build.
pub const PROTOCOL_VERSION: u32 = 1;

/// Largest accepted JSON frame, excluding the trailing newline.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Largest raw file payload returned inline by `files.read_bytes`. Base64
/// expansion keeps the resulting JSON frame below [`MAX_FRAME_BYTES`].
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// Largest raw payload carried by one file transfer chunk. Base64 expansion
/// keeps one JSON frame comfortably below [`MAX_FRAME_BYTES`].
pub const MAX_FILE_CHUNK_BYTES: usize = 4 * 1024 * 1024;

/// Largest total size accepted by a chunked upload session.
pub const MAX_UPLOAD_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Default interval between server-initiated heartbeat pings.
pub const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 15_000;

/// Capability advertised by servers that answer the `health` RPC.
pub const CAPABILITY_HEALTH: &str = "health";
/// Daemon-only RPC. True means the requesting connection may reconnect now.
/// False queues retirement after the last client leaves, subject to an idle check.
pub const METHOD_UPGRADE_WHEN_IDLE: &str = "server.upgradeWhenIdle";
/// Capability advertised by servers that answer the `echo` RPC.
pub const CAPABILITY_ECHO: &str = "echo";
/// Capability advertised by servers that manage opened workspaces.
pub const CAPABILITY_WORKSPACE: &str = "workspace";
/// Capability advertised by servers that host workspace file RPCs.
pub const CAPABILITY_FILES: &str = "files";
/// Capability advertised by servers that host repository Git RPCs.
pub const CAPABILITY_GIT: &str = "git";
/// Capability advertised by servers that push workspace change events.
pub const CAPABILITY_EVENTS: &str = "events";
/// Capability advertised by servers that host workspace search RPCs.
pub const CAPABILITY_SEARCH: &str = "search";

pub const METHOD_WORKSPACE_OPEN: &str = "workspace.open";
pub const METHOD_WORKSPACE_LIST: &str = "workspace.list";
pub const METHOD_WORKSPACE_CLOSE: &str = "workspace.close";
pub const METHOD_FILES_LIST: &str = "files.list";
pub const METHOD_FILES_STAT: &str = "files.stat";
pub const METHOD_FILES_READ: &str = "files.read";
pub const METHOD_FILES_READ_BYTES: &str = "files.read_bytes";
pub const METHOD_FILES_WRITE: &str = "files.write";
pub const METHOD_FILES_CREATE: &str = "files.create";
pub const METHOD_FILES_RENAME: &str = "files.rename";
pub const METHOD_FILES_COPY: &str = "files.copy";
pub const METHOD_FILES_DELETE: &str = "files.delete";
pub const METHOD_FILES_RESTORE_TRASH: &str = "files.restore_trash";
pub const METHOD_FILES_SEARCH: &str = "files.search";
pub const METHOD_FILES_FIND: &str = "files.find";
pub const METHOD_FILES_UPLOAD_BEGIN: &str = "files.upload.begin";
pub const METHOD_FILES_UPLOAD_CHUNK: &str = "files.upload.chunk";
pub const METHOD_FILES_UPLOAD_STATUS: &str = "files.upload.status";
pub const METHOD_FILES_UPLOAD_FINISH: &str = "files.upload.finish";
pub const METHOD_FILES_UPLOAD_CANCEL: &str = "files.upload.cancel";
pub const METHOD_FILES_DOWNLOAD_BEGIN: &str = "files.download.begin";
pub const METHOD_FILES_DOWNLOAD_CHUNK: &str = "files.download.chunk";
pub const METHOD_FILES_DOWNLOAD_STATUS: &str = "files.download.status";
pub const METHOD_FILES_DOWNLOAD_FINISH: &str = "files.download.finish";
pub const METHOD_FILES_DOWNLOAD_CANCEL: &str = "files.download.cancel";
pub const METHOD_GIT_STATUS: &str = "git.status";
pub const METHOD_GIT_DIFF: &str = "git.diff";
pub const METHOD_GIT_LOG: &str = "git.log";
pub const METHOD_GIT_SHOW: &str = "git.show";
pub const METHOD_GIT_BRANCHES: &str = "git.branches";
pub const METHOD_GIT_STAGE: &str = "git.stage";
pub const METHOD_GIT_UNSTAGE: &str = "git.unstage";
pub const METHOD_GIT_DISCARD: &str = "git.discard";
pub const METHOD_GIT_MERGE: &str = "git.merge";
pub const METHOD_GIT_REBASE: &str = "git.rebase";
pub const METHOD_GIT_CHERRY_PICK: &str = "git.cherry_pick";
pub const METHOD_GIT_REVERT: &str = "git.revert";
pub const METHOD_GIT_COMMIT: &str = "git.commit";
pub const METHOD_GIT_PUSH: &str = "git.push";
/// Poll a keyed push across connections to the same daemon.
pub const METHOD_GIT_PUSH_STATUS: &str = "git.push.status";
pub const METHOD_GIT_WORKTREE_CREATE: &str = "git.worktree.create";
pub const METHOD_FILES_OPEN_PARENT: &str = "files.open_parent";
pub const METHOD_GIT_BRANCH_CREATE: &str = "git.branch.create";
pub const METHOD_GIT_BRANCH_SWITCH: &str = "git.branch.switch";
pub const METHOD_GIT_BRANCH_DELETE: &str = "git.branch.delete";
pub const METHOD_EVENTS_SUBSCRIBE: &str = "events.subscribe";
pub const METHOD_EVENTS_UNSUBSCRIBE: &str = "events.unsubscribe";
pub const METHOD_EVENTS_SINCE: &str = "events.since";

/// Topic of a workspace file change batch.
pub const TOPIC_FILES_CHANGED: &str = "files.changed";
/// Topic raised when repository state may have changed.
pub const TOPIC_GIT_CHANGED: &str = "git.changed";
/// Topic of upload lifecycle and progress events. One event is published when
/// an upload session starts, whenever an accepted chunk advances `received`,
/// when the upload completes, and when an open session is cancelled.
pub const TOPIC_FILES_UPLOAD_PROGRESS: &str = "files.upload.progress";
/// Topic of download lifecycle and progress events. One event is published
/// when a download session starts, whenever a served chunk advances the
/// transferred byte count, when the download finishes, and when an open
/// session is cancelled.
pub const TOPIC_FILES_DOWNLOAD_PROGRESS: &str = "files.download.progress";
/// Topic of a synthetic event emitted when a live subscriber fell behind and
/// the server dropped events queued for its connection.
pub const TOPIC_EVENTS_LAGGED: &str = "events.lagged";

/// Target platform reported in the handshake.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformInfo {
    /// Operating system name, matching `std::env::consts::OS`.
    pub os: String,
    /// CPU architecture name, matching `std::env::consts::ARCH`.
    pub arch: String,
}

impl PlatformInfo {
    /// The platform this process is running on.
    pub fn current() -> Self {
        Self {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
        }
    }
}

/// Static description of a server build, printed by `--info` and used to
/// validate a remote binary before attaching to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub server_version: String,
    pub protocol_version: u32,
    pub platform: PlatformInfo,
    pub capabilities: Vec<String>,
}

/// Current on-disk revision when a file write or transfer lost a version check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRevision {
    pub current_etag: String,
    pub mtime: u64,
    pub size: u64,
}

/// Structured error carried by responses and control errors.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolError {
    pub code: ErrorCode,
    pub message: String,
    /// Whether retrying the same request later can succeed. Absent means no.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_revision: Option<FileRevision>,
}

impl ProtocolError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: None,
            file_revision: None,
        }
    }

    pub fn retryable(mut self) -> Self {
        self.retryable = Some(true);
        self
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for ProtocolError {}

/// Machine-readable error codes. Serialized in `snake_case`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// A frame was not valid JSON or did not match a client message.
    MalformedFrame,
    /// A frame exceeded [`MAX_FRAME_BYTES`].
    FrameTooLarge,
    /// The client's protocol version is not supported by this server.
    UnsupportedProtocol,
    /// A non-handshake message arrived before `hello`.
    HandshakeRequired,
    /// More than one `hello` arrived on the same connection.
    AlreadyInitialized,
    /// The requested RPC method does not exist.
    UnknownMethod,
    /// The request parameters did not match the method's contract.
    InvalidParams,
    /// The request was cancelled by the client.
    Cancelled,
    /// Another server instance already owns the state directory.
    AlreadyRunning,
    /// The client did not answer heartbeat pings.
    HeartbeatTimeout,
    /// A workspace, file or repository entry does not exist.
    NotFound,
    /// A create or rename target already exists.
    AlreadyExists,
    /// A write lost an optimistic-concurrency check.
    Conflict,
    /// The path names a directory where a file was required.
    IsDirectory,
    /// The path names a non-directory where a directory was required.
    NotADirectory,
    /// A non-recursive delete found a non-empty directory.
    NotEmpty,
    /// The request exceeded a server size limit.
    TooLarge,
    /// The operating system denied access.
    PermissionDenied,
    /// The requested operation is not supported for this entry.
    Unsupported,
    /// The workspace has no Git repository.
    NotARepository,
    /// Unexpected server-side failure.
    Internal,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MalformedFrame => "malformed_frame",
            Self::FrameTooLarge => "frame_too_large",
            Self::UnsupportedProtocol => "unsupported_protocol",
            Self::HandshakeRequired => "handshake_required",
            Self::AlreadyInitialized => "already_initialized",
            Self::UnknownMethod => "unknown_method",
            Self::InvalidParams => "invalid_params",
            Self::Cancelled => "cancelled",
            Self::AlreadyRunning => "already_running",
            Self::HeartbeatTimeout => "heartbeat_timeout",
            Self::NotFound => "not_found",
            Self::AlreadyExists => "already_exists",
            Self::Conflict => "conflict",
            Self::IsDirectory => "is_directory",
            Self::NotADirectory => "not_a_directory",
            Self::NotEmpty => "not_empty",
            Self::TooLarge => "too_large",
            Self::PermissionDenied => "permission_denied",
            Self::Unsupported => "unsupported",
            Self::NotARepository => "not_a_repository",
            Self::Internal => "internal",
        }
    }
}

/// Messages sent by the desktop client to the server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// First message on every connection; negotiates protocol and capabilities.
    Hello {
        protocol_version: u32,
        client_version: String,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    /// RPC request. `id` is chosen by the client and unique while in flight.
    Request {
        id: u64,
        method: String,
        #[serde(default)]
        params: Value,
    },
    /// Best-effort cancellation of an in-flight request.
    Cancel { id: u64 },
    /// Heartbeat probe; answered with `pong` carrying the same id.
    Ping { id: u64 },
    /// Reply to a server-initiated `ping`.
    Pong { id: u64 },
    /// Graceful close.
    Goodbye,
}

/// Messages sent by the server to the desktop client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// Response to a compatible `hello`.
    Welcome {
        protocol_version: u32,
        server_version: String,
        platform: PlatformInfo,
        capabilities: Vec<String>,
        heartbeat_interval_ms: u64,
    },
    /// RPC response. Exactly one of `result` and `error` is set.
    Response {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<ProtocolError>,
    },
    /// Event pushed by the server (reserved for subscriptions).
    Event {
        topic: String,
        seq: u64,
        #[serde(default)]
        payload: Value,
    },
    /// Connection-level protocol error without a request id.
    Error { error: ProtocolError },
    /// Heartbeat probe issued by the server.
    Ping { id: u64 },
    /// Reply to a client-initiated `ping`.
    Pong { id: u64 },
    /// Graceful acknowledgement of `goodbye`.
    Goodbye,
}

impl ServerMessage {
    pub fn response_ok(id: u64, result: Value) -> Self {
        Self::Response {
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn response_err(id: u64, error: ProtocolError) -> Self {
        Self::Response {
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// Result of the `health` RPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResult {
    pub status: String,
    pub server_version: String,
    pub protocol_version: u32,
    pub platform: PlatformInfo,
    pub uptime_ms: u64,
}

impl HealthResult {
    pub fn ok(server_version: impl Into<String>, platform: PlatformInfo, uptime_ms: u64) -> Self {
        Self {
            status: "ok".to_string(),
            server_version: server_version.into(),
            protocol_version: PROTOCOL_VERSION,
            platform,
            uptime_ms,
        }
    }
}

/// Parameters of the `echo` RPC.
pub fn echo_params(payload: Value) -> Value {
    serde_json::json!({ "payload": payload })
}

/// Payload returned by the `echo` RPC.
pub fn echo_payload(value: &Value) -> Result<Value, ProtocolError> {
    value
        .get("payload")
        .cloned()
        .ok_or_else(|| ProtocolError::new(ErrorCode::InvalidParams, "missing echo payload"))
}

/// Parameters of the `workspace.open` RPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenWorkspaceParams {
    /// Absolute path of the workspace root on the server host.
    pub root: String,
}

/// Public identity and version of one opened workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    /// Server-assigned id used by every workspace-scoped RPC.
    pub id: String,
    /// Canonical root path on the server host.
    pub root: String,
    /// Display name (the root directory name).
    pub name: String,
    /// Monotonic change generation; bumped by every watched batch.
    pub generation: u64,
}

/// Result of `workspace.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListWorkspacesResult {
    pub workspaces: Vec<WorkspaceInfo>,
}

/// Parameters of `workspace.close`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseWorkspaceParams {
    pub workspace_id: String,
}

/// Result of `workspace.close`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseWorkspaceResult {
    pub closed: bool,
}

/// Kind of a directory entry returned by the file RPCs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    Other,
}

/// One directory entry or stat result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    /// Workspace-relative path with `/` separators.
    pub path: String,
    pub kind: FileKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<u64>,
    pub has_children: bool,
}

/// One directory listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListing {
    pub workspace_id: String,
    pub path: String,
    pub entries: Vec<FileEntry>,
    pub truncated: bool,
}

/// Parameters of `files.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListFilesParams {
    pub workspace_id: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub show_hidden: bool,
}

/// Parameters of `files.stat` and `files.read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilePathParams {
    pub workspace_id: String,
    pub path: String,
}

/// Text encoding preserved across read/write. Mirrors `cob-fs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

/// Dominant line ending preserved across read/write. Mirrors `cob-fs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LineEnding {
    #[default]
    Lf,
    Crlf,
    Cr,
}

/// Result of `files.read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileContent {
    pub workspace_id: String,
    pub path: String,
    pub etag: String,
    pub mtime: u64,
    pub size: u64,
    pub language: String,
    pub binary: bool,
    pub image: bool,
    pub truncated: bool,
    pub line_count: usize,
    pub encoding: TextEncoding,
    pub eol: LineEnding,
    pub text: String,
}

/// Result of `files.read_bytes`: raw file bytes carried as base64.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileBytes {
    pub workspace_id: String,
    pub path: String,
    pub etag: String,
    pub mtime: u64,
    pub size: u64,
    /// Standard base64 of the raw file bytes.
    pub data: String,
}

/// Encode raw bytes as standard base64 for [`FileBytes`].
pub fn encode_file_bytes(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Decode the base64 payload of a [`FileBytes`] result.
pub fn decode_file_bytes(data: &str) -> Result<Vec<u8>, ProtocolError> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|error| {
            ProtocolError::new(
                ErrorCode::InvalidParams,
                format!("invalid base64 file data: {error}"),
            )
        })
}

/// Parameters of `files.upload.begin`. The upload writes raw bytes and
/// replaces the target atomically on `files.upload.finish`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadBeginParams {
    pub workspace_id: String,
    pub path: String,
    /// Total byte length when known up front; finishing with a different
    /// length is rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Conditional replace, matching [`WriteFileParams::expected_etag`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_etag: Option<String>,
    /// Bypass `expected_etag` and replace an existing target.
    #[serde(default)]
    pub force: bool,
    /// Optional idempotency key: retrying begin with the same key and
    /// parameters returns the same `upload_id` instead of starting a second
    /// session. Use `files.upload.status` to read the current progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Result of `files.upload.begin`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadBeginResult {
    pub upload_id: String,
    pub workspace_id: String,
    pub path: String,
    pub chunk_size: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// Parameters of `files.upload.chunk`. Chunks normally arrive in order at
/// `offset == received` and carry at most [`MAX_FILE_CHUNK_BYTES`] raw bytes.
/// Re-sending an already-received range whose bytes match the staged data is
/// accepted as an idempotent no-op and returns the current `received` offset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadChunkParams {
    pub upload_id: String,
    pub offset: u64,
    /// Standard base64 raw bytes.
    pub data: String,
    /// Optional idempotency key: retrying a chunk with the same key and
    /// parameters replays its cached `UploadProgress`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Result of `files.upload.chunk`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadProgress {
    pub upload_id: String,
    pub received: u64,
}

/// Parameters of `files.upload.status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadStatusParams {
    pub upload_id: String,
}

/// Result of `files.upload.status`: current progress of an open upload
/// session, used to resume after a dropped connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadStatusResult {
    pub upload_id: String,
    pub workspace_id: String,
    pub path: String,
    /// Bytes already accepted and staged for this upload.
    pub received: u64,
    /// Lowercase digest for detecting changed local prefixes during resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_sha1: Option<String>,
    pub chunk_size: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// Parameters of `files.upload.finish`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadFinishParams {
    pub upload_id: String,
    /// Optional idempotency key: retrying finish with the same key and
    /// parameters returns the original `FileWriteResult` without touching the
    /// target again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Parameters of `files.upload.cancel`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadCancelParams {
    pub upload_id: String,
}

/// Lifecycle state carried by a `files.upload.progress` event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadEventState {
    /// The upload session was opened and has received no bytes yet.
    Started,
    /// An accepted chunk advanced the received byte count.
    Progress,
    /// The upload was written to its target path.
    Completed,
    /// The open upload session was cancelled and its staged bytes discarded.
    Cancelled,
}

/// Payload of a `files.upload.progress` event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadProgressEvent {
    pub workspace_id: String,
    pub upload_id: String,
    pub path: String,
    pub state: UploadEventState,
    /// Bytes accepted so far (`size` when the upload completed).
    pub received: u64,
    /// Declared total size, or the final size once completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// Parameters of `files.download.begin`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadBeginParams {
    pub workspace_id: String,
    pub path: String,
}

/// Result of `files.download.begin`: immutable revision and size of the file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadBeginResult {
    pub download_id: String,
    pub workspace_id: String,
    pub path: String,
    pub size: u64,
    pub mtime: u64,
    pub etag: String,
    pub chunk_size: u32,
}

/// Parameters of `files.download.chunk`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadChunkParams {
    pub download_id: String,
    pub offset: u64,
    pub length: u32,
}

/// Result of `files.download.chunk`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChunk {
    pub download_id: String,
    pub offset: u64,
    /// Standard base64 raw bytes.
    pub data: String,
    pub eof: bool,
}

/// Parameters of `files.download.status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadStatusParams {
    pub download_id: String,
}

/// Result of `files.download.status`: current progress of an open download
/// session, used to inspect or resume after a dropped connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadStatusResult {
    pub download_id: String,
    pub workspace_id: String,
    pub path: String,
    /// Cumulative bytes returned by chunks of this session.
    pub transferred: u64,
    /// Size of the pinned file revision.
    pub size: u64,
    pub chunk_size: u32,
}

/// Parameters of `files.download.finish`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadFinishParams {
    pub download_id: String,
}

/// Parameters of `files.download.cancel`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadCancelParams {
    pub download_id: String,
}

/// Lifecycle state carried by a `files.download.progress` event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadEventState {
    /// The download session was opened and no bytes were served yet.
    Started,
    /// A served chunk advanced the transferred byte count.
    Progress,
    /// The download session was closed by `files.download.finish`.
    Completed,
    /// The open download session was cancelled.
    Cancelled,
}

/// Payload of a `files.download.progress` event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadProgressEvent {
    pub workspace_id: String,
    pub download_id: String,
    pub path: String,
    pub state: DownloadEventState,
    /// Cumulative bytes returned by chunks of this session. Overlapping or
    /// repeated range reads count every chunk served.
    pub transferred: u64,
    /// Size of the pinned file revision.
    pub size: u64,
}

/// Parameters of `files.write`. `expected_etag` makes the write conditional;
/// `force` bypasses the check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteFileParams {
    pub workspace_id: String,
    pub path: String,
    pub text: String,
    #[serde(default)]
    pub encoding: Option<TextEncoding>,
    #[serde(default)]
    pub eol: Option<LineEnding>,
    #[serde(default)]
    pub expected_etag: Option<String>,
    #[serde(default)]
    pub force: bool,
    /// Optional idempotency key for safe retries of this mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Result of `files.write`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileWriteResult {
    pub workspace_id: String,
    pub path: String,
    pub etag: String,
    pub mtime: u64,
    pub size: u64,
    pub line_count: usize,
}

/// Kind created by `files.create`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CreateKind {
    File,
    Dir,
}

/// Parameters of `files.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateFileParams {
    pub workspace_id: String,
    pub path: String,
    pub kind: CreateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Parameters of `files.rename` and `files.copy`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferFileParams {
    pub workspace_id: String,
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Parameters of `files.delete`. With `trash = true` the entry is moved to
/// the server host's system trash and `recursive` is ignored; when the trash
/// is unavailable the delete fails and the entry stays on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteFileParams {
    pub workspace_id: String,
    pub path: String,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default)]
    pub trash: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Result of `files.delete`. `recycled` is true only when the entry moved to
/// the system trash and can be restored with `files.restore_trash`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteFileResult {
    pub ok: bool,
    pub recycled: bool,
}

impl DeleteFileResult {
    /// A completed delete; `recycled` reports whether the entry is restorable.
    pub fn ok(recycled: bool) -> Self {
        Self { ok: true, recycled }
    }

    /// The entry moved to the system trash.
    pub fn recycled() -> Self {
        Self::ok(true)
    }

    /// The entry was removed permanently.
    pub fn permanent() -> Self {
        Self::ok(false)
    }

    /// The delete did not complete.
    pub fn failed() -> Self {
        Self {
            ok: false,
            recycled: false,
        }
    }
}

/// Parameters of `files.restore_trash`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreTrashParams {
    pub workspace_id: String,
    pub path: String,
}

/// Generic success result for mutations that return no payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationResult {
    pub ok: bool,
}

impl OperationResult {
    pub fn ok() -> Self {
        Self { ok: true }
    }
}

fn default_search_limit() -> usize {
    100
}

fn default_search_timeout_ms() -> u64 {
    2000
}

fn default_search_max_files() -> usize {
    5000
}

fn default_true() -> bool {
    true
}

/// Search flags mirroring `cob_search::SearchOptions`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchOptionsParams {
    /// Optional subsequence ranking for plain file-name searches.
    #[serde(default)]
    pub fuzzy: bool,
    /// Force the workspace host to rebuild the index for this query.
    #[serde(default)]
    pub refresh_index: bool,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default)]
    pub regex: bool,
    #[serde(default)]
    pub whole_word: bool,
    #[serde(default)]
    pub smart_case: bool,
    #[serde(default)]
    pub hidden: bool,
    /// Maximum number of matches returned; `0` means unlimited.
    #[serde(default = "default_search_limit")]
    pub limit: usize,
    #[serde(default = "default_search_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_search_max_files")]
    pub max_files: usize,
    /// Extra gitignore-style exclude globs.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Search-specific include globs; empty means every file.
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub preserve_case: bool,
    #[serde(default)]
    pub context_lines: usize,
    #[serde(default)]
    pub multiline: bool,
    #[serde(default = "default_true")]
    pub use_gitignore: bool,
}

impl Default for SearchOptionsParams {
    fn default() -> Self {
        Self {
            fuzzy: false,
            refresh_index: false,
            case_sensitive: false,
            regex: false,
            whole_word: false,
            smart_case: false,
            hidden: false,
            limit: default_search_limit(),
            timeout_ms: default_search_timeout_ms(),
            max_files: default_search_max_files(),
            exclude: Vec::new(),
            include: Vec::new(),
            preserve_case: false,
            context_lines: 0,
            multiline: false,
            use_gitignore: true,
        }
    }
}

/// Parameters of `files.search` (content search).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesSearchParams {
    pub workspace_id: String,
    pub query: String,
    #[serde(default)]
    pub options: SearchOptionsParams,
}

/// Parameters of `files.find` (file-name search).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesFindParams {
    pub workspace_id: String,
    pub query: String,
    #[serde(default)]
    pub options: SearchOptionsParams,
}

/// One content-search match. Byte offsets are relative to the decoded file
/// buffer returned by `files.read`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSearchHit {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub preview: String,
    pub match_start: usize,
    pub match_len: usize,
    pub start: usize,
    pub end: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_before: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_after: Vec<String>,
}

/// Result of `files.search`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesSearchResult {
    pub workspace_id: String,
    pub hits: Vec<FileSearchHit>,
    pub truncated: bool,
    pub timed_out: bool,
    pub files_scanned: usize,
    pub files_skipped: usize,
    pub elapsed_ms: u64,
}

/// One file-name search match.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFindHit {
    pub path: String,
    pub name: String,
    pub kind: FileKind,
    pub score: i32,
}

/// Result of `files.find`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesFindResult {
    pub workspace_id: String,
    pub hits: Vec<FileFindHit>,
    pub truncated: bool,
    pub timed_out: bool,
}

/// Parameters of workspace-scoped Git queries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatusParams {
    pub workspace_id: String,
}

/// One changed path in the Git status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitFileEntry {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orig_path: Option<String>,
    pub index: char,
    pub worktree: char,
    pub staged: bool,
    pub unstaged: bool,
    pub kind: String,
    pub label: String,
}

/// Result of `git.status`. A non-repository workspace returns
/// `is_repo = false` with empty fields instead of an error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStatusResult {
    pub workspace_id: String,
    pub generation: u64,
    pub is_repo: bool,
    pub root: String,
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub operation: String,
    pub files: Vec<GitFileEntry>,
    pub ignored: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Parameters of `git.diff`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiffParams {
    pub workspace_id: String,
    pub path: String,
    /// Original path for a renamed entry, so Git compares both endpoints in
    /// one patch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orig_path: Option<String>,
    #[serde(default)]
    pub staged: bool,
}

/// Optional complete context for an expandable, two-sided file view. The
/// compact patch in GitDiffResult::text stays compatible with older clients.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiffContext {
    /// None means the normal patch already includes every source line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    pub old_final_lf: bool,
    pub new_final_lf: bool,
}

/// Result of `git.diff`: unified patch for one file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiffResult {
    pub workspace_id: String,
    pub generation: u64,
    pub path: String,
    pub staged: bool,
    /// Opaque version of both sides, absent on hosts without hunk support.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<GitDiffContext>,
    pub text: String,
    pub binary: bool,
    pub truncated: bool,
}

fn default_git_log_limit() -> u32 {
    50
}

/// Parameters of `git.log`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLogParams {
    #[serde(default)]
    pub offset: u32,
    pub workspace_id: String,
    #[serde(default = "default_git_log_limit")]
    pub limit: u32,
}

/// One commit summary from `git.log`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommitEntry {
    pub hash: String,
    pub author: String,
    pub date: String,
    pub subject: String,
}

/// Result of `git.log`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLogResult {
    pub workspace_id: String,
    pub generation: u64,
    pub commits: Vec<GitCommitEntry>,
}

/// Parameters of `git.show`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitShowParams {
    pub workspace_id: String,
    pub revision: String,
}

/// Result of `git.show`: commit metadata plus its unified patch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitShowResult {
    pub workspace_id: String,
    pub generation: u64,
    pub hash: String,
    pub author: String,
    pub date: String,
    /// Full commit message: subject, blank line, body.
    pub message: String,
    pub patch: String,
    /// Whether the server returned an incomplete patch.
    pub truncated: bool,
}

/// Parameters of `git.branches`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranchesParams {
    pub workspace_id: String,
}

/// One branch row from `git.branches`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranchEntry {
    pub name: String,
    pub current: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

/// Result of `git.branches`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranchesResult {
    pub workspace_id: String,
    pub generation: u64,
    pub branches: Vec<GitBranchEntry>,
}

/// Parameters of `git.stage` and `git.unstage`. With `all = true` every
/// change is staged/unstaged and `paths` is ignored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPathsParams {
    pub workspace_id: String,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub all: bool,
    /// Optional idempotency key for safe retries of this mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Parameters of `git.discard`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitDiscardParams {
    pub workspace_id: String,
    #[serde(default)]
    pub paths: Vec<String>,
    /// Discard the staged copy (index + working tree) instead of only the
    /// working-tree changes.
    #[serde(default)]
    pub staged: bool,
    /// Optional idempotency key for safe retries of this mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitIntegrationAction {
    Start,
    Continue,
    Abort,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitIntegrationParams {
    pub workspace_id: String,
    pub action: GitIntegrationAction,
    pub target: Option<String>,
    pub idempotency_key: Option<String>,
}

/// Parameters of `git.commit`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommitParams {
    pub workspace_id: String,
    pub message: String,
    #[serde(default)]
    pub amend: bool,
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    pub sign_off: bool,
    #[serde(default)]
    pub no_verify: bool,
    #[serde(default)]
    pub allow_empty: bool,
    /// Optional idempotency key for safe retries of this mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Result of `git.commit` with the new commit hash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommitResult {
    pub workspace_id: String,
    pub hash: String,
}

/// Sanitized snapshot. Only the server's fixed phase names cross the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPushStatus {
    pub phase: String,
    pub error: Option<ProtocolError>,
}

/// Parameters of `git.push`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitPushParams {
    pub workspace_id: String,
    /// Optional idempotency key for safe retries of this mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Parameters of `git.branch.create` and `git.branch.switch`.
/// `git.branch.create` creates the branch and checks it out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranchParams {
    pub workspace_id: String,
    pub name: String,
    /// Optional idempotency key for safe retries of this mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Parameters of `git.branch.delete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranchDeleteParams {
    pub workspace_id: String,
    pub name: String,
    #[serde(default)]
    pub force: bool,
    /// Optional idempotency key for safe retries of this mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Parameters of `events.subscribe`. Repeating a subscription for the same
/// workspace merges the topic filter; an empty `topics` list subscribes to
/// every topic (including topics introduced later).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeEventsParams {
    pub workspace_id: String,
    /// Topics to receive; empty means all topics. Unknown topics simply match
    /// no events.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
}

/// Result of `events.subscribe`: the workspace position the client starts from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeEventsResult {
    pub workspace_id: String,
    pub generation: u64,
    /// Sequence of the newest event at subscription time; later events have
    /// higher sequence numbers.
    pub seq: u64,
}

/// Parameters of `events.unsubscribe`. An empty `topics` list removes the
/// connection's whole subscription for one workspace; otherwise only the
/// listed topics are removed and the remaining filter is kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsubscribeEventsParams {
    pub workspace_id: String,
    /// Topics to remove; empty removes the whole workspace subscription.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
}

/// Result of `events.unsubscribe`. `unsubscribed` is true when the connection
/// no longer has a subscription for that workspace; `removed_topics` lists the
/// topics actually removed by this call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsubscribeEventsResult {
    pub workspace_id: String,
    pub unsubscribed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_topics: Vec<String>,
}

/// Parameters of `events.since`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsSinceParams {
    pub workspace_id: String,
    /// Last sequence the client already applied.
    #[serde(default)]
    pub after_seq: u64,
    /// Optional topic filter; empty means every retained topic.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
}

/// One retained event record returned by `events.since`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventRecord {
    pub topic: String,
    pub seq: u64,
    #[serde(default)]
    pub payload: Value,
}

/// Result of `events.since`. When `reset` is true the requested position is
/// no longer retained and the client must reload snapshots (list directories,
/// re-query Git status).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventsSinceResult {
    pub workspace_id: String,
    pub generation: u64,
    pub seq: u64,
    pub events: Vec<EventRecord>,
    pub reset: bool,
}

/// Payload of a `files.changed` event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesChangedPayload {
    pub workspace_id: String,
    pub generation: u64,
    /// All changed workspace-relative paths in the batch, sorted.
    pub paths: Vec<String>,
    /// Subset of `paths` from structural events (create/remove/rename).
    pub tree_paths: Vec<String>,
    /// The burst exceeded the server path cap; reload loaded directories.
    pub overflow: bool,
    /// Repository state may have changed with this batch.
    pub git_changed: bool,
}

/// Payload of a `git.changed` event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitChangedPayload {
    pub workspace_id: String,
    pub generation: u64,
}

/// Payload of an `events.lagged` event. The connection's event queue filled up
/// and `dropped` events were omitted; the client should resync with
/// `events.since` (using the last applied sequence) or reload snapshots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsLaggedPayload {
    pub workspace_id: String,
    /// Number of events omitted since the last delivered event.
    pub dropped: u64,
    /// Sequence of the newest omitted event.
    pub seq: u64,
}

/// Failure while reading or writing a protocol frame.
#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    TooLarge { limit: usize },
    Encode(serde_json::Error),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "frame I/O error: {error}"),
            Self::TooLarge { limit } => write!(f, "frame exceeds {limit} bytes"),
            Self::Encode(error) => write!(f, "frame encode error: {error}"),
        }
    }
}

impl std::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Encode(error) => Some(error),
            Self::TooLarge { .. } => None,
        }
    }
}

impl From<io::Error> for FrameError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Encode one message as a single JSON line without the trailing newline.
pub fn encode<T: Serialize>(message: &T) -> Result<Vec<u8>, FrameError> {
    serde_json::to_vec(message).map_err(FrameError::Encode)
}

/// Decode one JSON frame into a typed message.
pub fn decode<T: DeserializeOwned>(frame: &[u8]) -> Result<T, ProtocolError> {
    if frame.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::new(
            ErrorCode::FrameTooLarge,
            format!("frame exceeds {MAX_FRAME_BYTES} bytes"),
        ));
    }
    serde_json::from_slice(frame).map_err(|error| {
        ProtocolError::new(
            ErrorCode::MalformedFrame,
            format!("invalid message: {error}"),
        )
    })
}

/// Read one newline-terminated frame, bounded by [`MAX_FRAME_BYTES`].
///
/// Returns `Ok(None)` at a clean EOF before any byte of the next frame. A bare
/// `\r\n` terminator is accepted; the returned buffer excludes the terminator.
pub fn read_frame<R: BufRead>(reader: &mut R) -> Result<Option<Vec<u8>>, FrameError> {
    let mut frame = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if frame.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&byte| byte == b'\n') {
            if frame.len() + pos > MAX_FRAME_BYTES {
                // Consume the rest of the oversized line so callers can keep
                // reading subsequent frames.
                reader.consume(pos + 1);
                return Err(FrameError::TooLarge {
                    limit: MAX_FRAME_BYTES,
                });
            }
            frame.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            break;
        }
        let len = available.len();
        if frame.len() + len > MAX_FRAME_BYTES {
            reader.consume(len);
            return Err(FrameError::TooLarge {
                limit: MAX_FRAME_BYTES,
            });
        }
        frame.extend_from_slice(available);
        reader.consume(len);
    }
    if frame.last() == Some(&b'\r') {
        frame.pop();
    }
    Ok(Some(frame))
}

/// Write one message as a JSON line and flush it.
pub fn write_message<W: Write, T: Serialize>(
    writer: &mut W,
    message: &T,
) -> Result<(), FrameError> {
    let mut bytes = encode(message)?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge {
            limit: MAX_FRAME_BYTES,
        });
    }
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

/// A large Git result travels as consecutive response frames with the same id.
/// Split the serialized result on UTF-8 boundaries before escaping it again.
pub fn write_git_result<W: Write>(out: &mut W, id: u64, value: Value) -> Result<(), FrameError> {
    let response = ServerMessage::response_ok(id, value);
    match write_message(out, &response) {
        Err(FrameError::TooLarge { .. }) => {}
        result => return result,
    }
    let ServerMessage::Response { result: Some(value), .. } = response else {
        unreachable!()
    };
    if !(value.get("patch").is_some() || value.get("text").is_some()) {
        return write_message(out, &ServerMessage::response_err(id,
            ProtocolError::new(ErrorCode::FrameTooLarge, "response exceeds frame limit")));
    }
    let json = serde_json::to_string(&value).map_err(FrameError::Encode)?;
    let mut rest = json.as_str();
    while !rest.is_empty() {
        // JSON text only needs quotes and backslashes escaped a second time.
        let end = rest.floor_char_boundary((MAX_FRAME_BYTES / 3).min(rest.len()));
        let (part, tail) = rest.split_at(end);
        let chunk = serde_json::json!({"_cob_git_part": part, "last": tail.is_empty()});
        write_message(out, &ServerMessage::response_ok(id, chunk))?;
        rest = tail;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn client_message_round_trips_as_tagged_json() {
        let messages = vec![
            ClientMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_version: "0.2.4".into(),
                capabilities: vec!["health".into()],
            },
            ClientMessage::Request {
                id: 7,
                method: "health".into(),
                params: serde_json::json!({}),
            },
            ClientMessage::Cancel { id: 7 },
            ClientMessage::Ping { id: 9 },
            ClientMessage::Pong { id: 9 },
            ClientMessage::Goodbye,
        ];
        let mut wire = Vec::new();
        for message in &messages {
            write_message(&mut wire, message).unwrap();
        }
        let mut reader = Cursor::new(wire);
        for expected in &messages {
            let frame = read_frame(&mut reader).unwrap().unwrap();
            let decoded: ClientMessage = decode(&frame).unwrap();
            assert_eq!(&decoded, expected);
        }
        assert!(read_frame(&mut reader).unwrap().is_none());
    }

    #[test]
    fn server_messages_omit_absent_response_fields() {
        let ok = ServerMessage::response_ok(1, serde_json::json!({"status":"ok"}));
        let text = String::from_utf8(encode(&ok).unwrap()).unwrap();
        assert!(text.contains("\"type\":\"response\""));
        assert!(!text.contains("\"error\""));

        let err =
            ServerMessage::response_err(2, ProtocolError::new(ErrorCode::UnknownMethod, "nope"));
        let text = String::from_utf8(encode(&err).unwrap()).unwrap();
        assert!(text.contains("\"code\":\"unknown_method\""));
        assert!(!text.contains("\"result\""));
    }

    #[test]
    fn read_frame_accepts_crlf_and_bare_eof_tail() {
        let mut reader = Cursor::new(b"{\"type\":\"goodbye\"}\r\n{\"type\":\"goodbye\"}".to_vec());
        let first = read_frame(&mut reader).unwrap().unwrap();
        assert_eq!(
            decode::<ClientMessage>(&first).unwrap(),
            ClientMessage::Goodbye
        );
        // A trailing frame without newline is still surfaced at EOF.
        let second = read_frame(&mut reader).unwrap().unwrap();
        assert_eq!(
            decode::<ClientMessage>(&second).unwrap(),
            ClientMessage::Goodbye
        );
        assert!(read_frame(&mut reader).unwrap().is_none());
    }

    #[test]
    fn oversized_frame_is_rejected_without_unbounded_allocation() {
        let mut input = vec![b'x'; MAX_FRAME_BYTES + 1];
        input.push(b'\n');
        input.extend_from_slice(b"{}\n");
        let mut reader = Cursor::new(input);
        let error = read_frame(&mut reader).unwrap_err();
        assert!(matches!(error, FrameError::TooLarge { .. }));
        // The reader stays aligned on the next frame after the oversized line.
        let next = read_frame(&mut reader).unwrap().unwrap();
        assert_eq!(next, b"{}");
    }

    #[test]
    fn malformed_json_maps_to_malformed_frame() {
        let error = decode::<ClientMessage>(b"not-json").unwrap_err();
        assert_eq!(error.code, ErrorCode::MalformedFrame);
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn health_result_round_trips() {
        let health = HealthResult::ok(
            "0.2.4",
            PlatformInfo {
                os: "linux".into(),
                arch: "x86_64".into(),
            },
            123,
        );
        let value = serde_json::to_value(&health).unwrap();
        let decoded: HealthResult = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, health);
    }

    #[test]
    fn workspace_and_file_params_apply_serde_defaults() {
        let list: ListFilesParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1"
        }))
        .unwrap();
        assert_eq!(list.path, "");
        assert!(!list.show_hidden);

        let log: GitLogParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1"
        }))
        .unwrap();
        assert_eq!(log.limit, 50);

        let encoding = serde_json::to_value(TextEncoding::Utf16Le).unwrap();
        assert_eq!(encoding, serde_json::json!("utf16-le"));
        let eol = serde_json::to_value(LineEnding::Crlf).unwrap();
        assert_eq!(eol, serde_json::json!("crlf"));

        let write: WriteFileParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1",
            "path": "a.txt",
            "text": "hi"
        }))
        .unwrap();
        assert_eq!(write.idempotency_key, None);
        let delete: DeleteFileParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1",
            "path": "a.txt"
        }))
        .unwrap();
        assert_eq!(delete.idempotency_key, None);
        assert!(!delete.trash);
        let trashed: DeleteFileParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1",
            "path": "a.txt",
            "trash": true
        }))
        .unwrap();
        assert!(trashed.trash);
        let restore: RestoreTrashParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1",
            "path": "a.txt"
        }))
        .unwrap();
        assert_eq!(
            restore,
            RestoreTrashParams {
                workspace_id: "ws-1".into(),
                path: "a.txt".into(),
            }
        );
        assert_eq!(METHOD_FILES_RESTORE_TRASH, "files.restore_trash");
        let recycled: DeleteFileResult =
            serde_json::from_value(serde_json::to_value(DeleteFileResult::recycled()).unwrap())
                .unwrap();
        assert_eq!(
            recycled,
            DeleteFileResult {
                ok: true,
                recycled: true
            }
        );
        assert_eq!(
            DeleteFileResult::permanent(),
            DeleteFileResult {
                ok: true,
                recycled: false
            }
        );
        assert_eq!(DeleteFileResult::ok(false), DeleteFileResult::permanent());
        assert_eq!(
            DeleteFileResult::failed(),
            DeleteFileResult {
                ok: false,
                recycled: false
            }
        );
        let finish: UploadFinishParams = serde_json::from_value(serde_json::json!({
            "upload_id": "upload-1"
        }))
        .unwrap();
        assert_eq!(finish.idempotency_key, None);
    }

    #[test]
    fn event_subscription_params_default_to_all_topics() {
        let subscribe: SubscribeEventsParams =
            serde_json::from_value(serde_json::json!({"workspace_id": "ws-1"})).unwrap();
        assert!(subscribe.topics.is_empty());
        let since: EventsSinceParams =
            serde_json::from_value(serde_json::json!({"workspace_id": "ws-1"})).unwrap();
        assert_eq!(since.after_seq, 0);
        assert!(since.topics.is_empty());

        let unsubscribe: UnsubscribeEventsParams =
            serde_json::from_value(serde_json::json!({"workspace_id": "ws-1"})).unwrap();
        assert_eq!(unsubscribe.workspace_id, "ws-1");
        assert!(unsubscribe.topics.is_empty());
        let result = UnsubscribeEventsResult {
            workspace_id: "ws-1".into(),
            unsubscribed: true,
            removed_topics: vec!["files.changed".into()],
        };
        let value = serde_json::to_value(&result).unwrap();
        assert_eq!(
            serde_json::from_value::<UnsubscribeEventsResult>(value).unwrap(),
            result
        );
        let lagged = EventsLaggedPayload {
            workspace_id: "ws-1".into(),
            dropped: 12,
            seq: 40,
        };
        let value = serde_json::to_value(&lagged).unwrap();
        assert_eq!(
            serde_json::from_value::<EventsLaggedPayload>(value).unwrap(),
            lagged
        );
        assert_eq!(TOPIC_EVENTS_LAGGED, "events.lagged");
    }

    #[test]
    fn domain_error_codes_are_snake_case() {
        assert_eq!(ErrorCode::NotFound.as_str(), "not_found");
        assert_eq!(ErrorCode::AlreadyExists.as_str(), "already_exists");
        assert_eq!(ErrorCode::NotARepository.as_str(), "not_a_repository");
        let encoded = serde_json::to_value(ErrorCode::PermissionDenied).unwrap();
        assert_eq!(encoded, serde_json::json!("permission_denied"));
    }

    #[test]
    fn search_and_git_mutation_params_apply_defaults_and_round_trip() {
        let options: SearchOptionsParams = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(options, SearchOptionsParams::default());
        assert_eq!(options.limit, 100);
        assert_eq!(options.timeout_ms, 2000);
        assert_eq!(options.max_files, 5000);
        assert!(options.use_gitignore);

        let find: FilesFindParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1",
            "query": "main"
        }))
        .unwrap();
        assert_eq!(find.options, SearchOptionsParams::default());

        let hit = FileSearchHit {
            path: "src/main.rs".into(),
            line: 2,
            column: 5,
            preview: "hello".into(),
            match_start: 4,
            match_len: 5,
            start: 11,
            end: 16,
            context_before: vec!["fn main() {".into()],
            context_after: vec![],
        };
        let result = FilesSearchResult {
            workspace_id: "ws-1".into(),
            hits: vec![hit],
            truncated: false,
            timed_out: false,
            files_scanned: 1,
            files_skipped: 0,
            elapsed_ms: 3,
        };
        let value = serde_json::to_value(&result).unwrap();
        assert_eq!(
            serde_json::from_value::<FilesSearchResult>(value).unwrap(),
            result
        );

        let stage: GitPathsParams =
            serde_json::from_value(serde_json::json!({"workspace_id": "ws-1"})).unwrap();
        assert!(stage.paths.is_empty());
        assert!(!stage.all);
        assert_eq!(stage.idempotency_key, None);

        let delete: GitBranchDeleteParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1",
            "name": "old"
        }))
        .unwrap();
        assert!(!delete.force);
        assert_eq!(delete.idempotency_key, None);

        let commit: GitCommitParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1",
            "message": "msg"
        }))
        .unwrap();
        assert!(!commit.amend && !commit.all && !commit.sign_off);
        assert!(!commit.no_verify && !commit.allow_empty);
        assert_eq!(commit.idempotency_key, None);

        let push: GitPushParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1"
        }))
        .unwrap();
        assert_eq!(push.idempotency_key, None);
        let branch: GitBranchParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1",
            "name": "main"
        }))
        .unwrap();
        assert_eq!(branch.idempotency_key, None);
        let discard: GitDiscardParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1"
        }))
        .unwrap();
        assert_eq!(discard.idempotency_key, None);

        let diff: GitDiffParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1",
            "path": "src/lib.rs"
        }))
        .unwrap();
        assert_eq!(diff.orig_path, None);
        assert!(!diff.staged);

        let show: GitShowResult = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1",
            "generation": 2,
            "hash": "abc",
            "author": "A",
            "date": "D",
            "message": "m",
            "patch": "p",
            "truncated": false
        }))
        .unwrap();
        assert_eq!(show.hash, "abc");
        assert!(!show.truncated);
    }

    #[test]
    fn file_transfer_params_round_trip() {
        let begin: UploadBeginParams = serde_json::from_value(serde_json::json!({
            "workspace_id": "ws-1",
            "path": "blob.bin"
        }))
        .unwrap();
        assert_eq!(begin.size, None);
        assert_eq!(begin.expected_etag, None);
        assert!(!begin.force);
        assert_eq!(begin.idempotency_key, None);

        let result = UploadBeginResult {
            upload_id: "upload-1".into(),
            workspace_id: "ws-1".into(),
            path: "blob.bin".into(),
            chunk_size: MAX_FILE_CHUNK_BYTES as u32,
            size: Some(10),
        };
        let value = serde_json::to_value(&result).unwrap();
        assert_eq!(
            serde_json::from_value::<UploadBeginResult>(value).unwrap(),
            result
        );

        let uploaded_chunk: UploadChunkParams = serde_json::from_value(serde_json::json!({
            "upload_id": "upload-1",
            "offset": 0,
            "data": encode_file_bytes(b"abc")
        }))
        .unwrap();
        assert_eq!(uploaded_chunk.idempotency_key, None);
        let status = UploadStatusResult {
            prefix_sha1: None,
            upload_id: "upload-1".into(),
            workspace_id: "ws-1".into(),
            path: "blob.bin".into(),
            received: 3,
            chunk_size: MAX_FILE_CHUNK_BYTES as u32,
            size: Some(10),
        };
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(
            serde_json::from_value::<UploadStatusResult>(value).unwrap(),
            status
        );
        assert_eq!(METHOD_FILES_UPLOAD_STATUS, "files.upload.status");

        let progress_event = UploadProgressEvent {
            workspace_id: "ws-1".into(),
            upload_id: "upload-1".into(),
            path: "blob.bin".into(),
            state: UploadEventState::Progress,
            received: 3,
            size: Some(10),
        };
        let value = serde_json::to_value(&progress_event).unwrap();
        assert_eq!(
            value.get("state"),
            Some(&serde_json::json!("progress")),
            "upload event states are snake_case"
        );
        assert_eq!(
            serde_json::from_value::<UploadProgressEvent>(value).unwrap(),
            progress_event
        );
        assert_eq!(TOPIC_FILES_UPLOAD_PROGRESS, "files.upload.progress");

        let chunk_params: DownloadChunkParams = serde_json::from_value(serde_json::json!({
            "download_id": "download-1",
            "offset": 4,
            "length": 16
        }))
        .unwrap();
        assert_eq!(chunk_params.offset, 4);
        let chunk = FileChunk {
            download_id: "download-1".into(),
            offset: 4,
            data: encode_file_bytes(b"data"),
            eof: true,
        };
        let value = serde_json::to_value(&chunk).unwrap();
        assert_eq!(serde_json::from_value::<FileChunk>(value).unwrap(), chunk);

        let download_status = DownloadStatusResult {
            download_id: "download-1".into(),
            workspace_id: "ws-1".into(),
            path: "blob.bin".into(),
            transferred: 4,
            size: 10,
            chunk_size: MAX_FILE_CHUNK_BYTES as u32,
        };
        let value = serde_json::to_value(&download_status).unwrap();
        assert_eq!(
            serde_json::from_value::<DownloadStatusResult>(value).unwrap(),
            download_status
        );
        let status_params = DownloadStatusParams {
            download_id: "download-1".into(),
        };
        let value = serde_json::to_value(&status_params).unwrap();
        assert_eq!(
            serde_json::from_value::<DownloadStatusParams>(value).unwrap(),
            status_params
        );
        assert_eq!(METHOD_FILES_DOWNLOAD_STATUS, "files.download.status");

        let cancel = DownloadCancelParams {
            download_id: "download-1".into(),
        };
        let value = serde_json::to_value(&cancel).unwrap();
        assert_eq!(
            serde_json::from_value::<DownloadCancelParams>(value).unwrap(),
            cancel
        );
        assert_eq!(METHOD_FILES_DOWNLOAD_CANCEL, "files.download.cancel");

        let download_event = DownloadProgressEvent {
            workspace_id: "ws-1".into(),
            download_id: "download-1".into(),
            path: "blob.bin".into(),
            state: DownloadEventState::Progress,
            transferred: 4,
            size: 10,
        };
        let value = serde_json::to_value(&download_event).unwrap();
        assert_eq!(
            value.get("state"),
            Some(&serde_json::json!("progress")),
            "download event states are snake_case"
        );
        assert_eq!(
            serde_json::from_value::<DownloadProgressEvent>(value).unwrap(),
            download_event
        );
        assert_eq!(TOPIC_FILES_DOWNLOAD_PROGRESS, "files.download.progress");
    }

    #[test]
    fn file_bytes_helpers_round_trip_base64() {
        let bytes = b"\x00hello\xff\n";
        let encoded = encode_file_bytes(bytes);
        assert_eq!(decode_file_bytes(&encoded).unwrap(), bytes);
        let error = decode_file_bytes("not base64!").unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParams);

        let result = FileBytes {
            workspace_id: "ws-1".into(),
            path: "img.png".into(),
            etag: "1-2-abc".into(),
            mtime: 3,
            size: bytes.len() as u64,
            data: encoded,
        };
        let value = serde_json::to_value(&result).unwrap();
        assert_eq!(serde_json::from_value::<FileBytes>(value).unwrap(), result);
    }

    #[test]
    fn file_and_git_results_round_trip() {
        let listing = FileListing {
            workspace_id: "ws-1".into(),
            path: "src".into(),
            entries: vec![FileEntry {
                name: "lib.rs".into(),
                path: "src/lib.rs".into(),
                kind: FileKind::File,
                size: Some(12),
                mtime: Some(34),
                has_children: false,
            }],
            truncated: false,
        };
        let value = serde_json::to_value(&listing).unwrap();
        assert_eq!(
            serde_json::from_value::<FileListing>(value).unwrap(),
            listing
        );

        let status = GitStatusResult {
            workspace_id: "ws-1".into(),
            generation: 3,
            is_repo: true,
            root: "/tmp/ws".into(),
            branch: "main".into(),
            upstream: Some("origin/main".into()),
            ahead: 1,
            behind: 0,
            operation: "none".into(),
            files: vec![GitFileEntry {
                path: "a.txt".into(),
                orig_path: None,
                index: 'M',
                worktree: '.',
                staged: true,
                unstaged: false,
                kind: "modified".into(),
                label: "M".into(),
            }],
            ignored: vec!["target/".into()],
            error: None,
        };
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(
            serde_json::from_value::<GitStatusResult>(value).unwrap(),
            status
        );
    }
}
