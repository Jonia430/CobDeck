//! Desktop adapter for the workspace file, search, Git, event and chunked
//! transfer RPCs of `cobdeck-server`.
//!
//! The server is the authority for all workspace files. This module only
//! translates between the desktop `cob-fs`/`cob-search` models and the
//! protocol DTOs and returns results through [`FsReply`].
//!
//! Search runs on the workspace host. Superseded requests send protocol
//! Cancel with their own id, leaving the SSH connection available for other RPCs.
//!
//! Git write wrappers send the existing `git.*` mutation RPCs through the
//! same request/error channel. They always send `idempotency_key: None` (the
//! field is omitted on the wire), so the server cannot replay a cached result
//! for a retried mutation.
//!
//! Chunked uploads and downloads report `(done, total)` byte progress and
//! honor a cooperative [`Cancellation`] between chunks and while a chunk
//! request is in flight. Any failure or cancellation after a session is opened
//! sends `files.upload.cancel` / `files.download.cancel` so the server drops
//! its staged session; a pre-cancelled transfer opens no session at all. The
//! resumable download path (`begin_download` / `resume_download`) differs: its
//! session stays open after an error or cooperative cancellation so the caller
//! can retry, and `download_cancel` releases it explicitly.
//!
//! An [`EventSubscription`] wraps one connection's pushed events, filters them
//! to its workspace, and exposes `events.unsubscribe` / `events.since` through
//! [`FsReply`]. Server-side topic filters are per connection, so subscribing
//! again merges topics and unsubscribing affects every handle on that client.

use std::sync::Arc;
use std::time::Duration;

use cob_fs::{Cancellation, FsError};
use cob_server_bootstrap::{BootstrapError, ServerInstall, open_stdio_stream_with_ttl};
use cob_server_client::{Client, ClientError, ClientIdentity};
use cob_server_protocol::{
    ErrorCode, METHOD_WORKSPACE_OPEN, OpenWorkspaceParams, OperationResult, ProtocolError,
    WorkspaceInfo,
};
use cob_ssh::SshControl;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::backend::FsReply;
use crate::runtime;

mod events;
mod files;
mod git;
mod search;
mod transfers;

pub(crate) use events::EventSubscription;

/// A workspace opened on a `cobdeck-server` connection.
///
/// The adapter is cheap to clone so each [`FsReply`] future can own a clone
/// and run on the desktop Tokio runtime while sharing the same protocol
/// client and workspace id.
#[derive(Clone)]
pub(crate) struct ServerFs {
    client: Arc<Client>,
    workspace: WorkspaceInfo,
}

impl ServerFs {
    /// Open `root` on an already handshaken client and bind the adapter to the
    /// server-assigned workspace id.
    pub(crate) async fn open(client: Arc<Client>, root: &str) -> Result<Self, FsError> {
        let workspace: WorkspaceInfo = client
            .request_typed(
                METHOD_WORKSPACE_OPEN,
                &OpenWorkspaceParams {
                    root: root.to_string(),
                },
            )
            .await
            .map_err(|error| map_client_error(error, root))?;
        Ok(Self { client, workspace })
    }

    pub(crate) async fn open_parent(client: Arc<Client>, root: &str) -> Result<Self, FsError> {
        use cob_server_protocol::METHOD_FILES_OPEN_PARENT;
        if !client
            .welcome()
            .capabilities
            .iter()
            .any(|c| c == METHOD_FILES_OPEN_PARENT)
        {
            return Self::open(client, root).await;
        }
        let workspace = client
            .request_typed(
                METHOD_FILES_OPEN_PARENT,
                &OpenWorkspaceParams {
                    root: root.to_owned(),
                },
            )
            .await
            .map_err(|e| map_client_error(e, root))?;
        Ok(Self { client, workspace })
    }

    /// Adopt a workspace the caller already opened (for example after a
    /// `workspace.open` issued for another subsystem).
    pub(crate) fn from_workspace(client: Arc<Client>, workspace: WorkspaceInfo) -> Self {
        Self { client, workspace }
    }

    /// The handshaken protocol client shared by every server-backed operation
    /// in this workspace, including projected terminal sessions.
    pub(crate) fn client(&self) -> Arc<Client> {
        Arc::clone(&self.client)
    }

    /// Bootstrap, launch and handshake a server over SSH without opening a
    /// workspace. Shared by workspace connection and session reconnects.
    pub(crate) async fn handshake_client(
        control: &SshControl,
        home: &str,
        install: &ServerInstall,
        identity: ClientIdentity,
    ) -> Result<Arc<Client>, FsError> {
        let stream = open_stdio_stream_with_ttl(control, install, None)
            .await
            .map_err(map_bootstrap_error)?;
        let (client, _) = Client::connect(stream, identity)
            .await
            .map_err(|error| match error {
                ClientError::Protocol(ref detail)
                    if detail.code == ErrorCode::UnsupportedProtocol =>
                {
                    FsError::Io(format!(
                        "{} ({error})",
                        crate::i18n::tr("Server 协议不兼容，请在保存会话后更新并重启远程服务")
                    ))
                }
                _ => map_client_error(error, home),
            })?;
        Ok(Arc::new(client))
    }

    pub(crate) fn workspace(&self) -> &WorkspaceInfo {
        &self.workspace
    }

    /// Canonical workspace root reported by the server.
    pub(crate) fn root(&self) -> &str {
        &self.workspace.root
    }

    async fn request<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
        path: &str,
    ) -> Result<R, FsError> {
        self.client
            .request_typed(method, params)
            .await
            .map_err(|error| map_client_error(error, path))
    }
}

/// Run one server RPC on the desktop Tokio runtime and return its channel.
fn pending<T, F>(work: F) -> FsReply<T>
where
    T: Send + 'static,
    F: std::future::Future<Output = Result<T, FsError>> + Send + 'static,
{
    let (tx, rx) = async_channel::bounded(1);
    runtime::runtime().spawn(async move {
        let result = work.await;
        let _ = tx.send(result).await;
    });
    FsReply::Pending(rx)
}

async fn cancellation(cancel: Option<&Cancellation>) {
    let Some(token) = cancel else {
        return std::future::pending().await;
    };
    while !token.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn ensure_operation(result: OperationResult, operation: &str) -> Result<(), FsError> {
    if result.ok {
        Ok(())
    } else {
        Err(FsError::Io(format!("server did not complete {operation}")))
    }
}

fn map_bootstrap_error(error: BootstrapError) -> FsError {
    FsError::Io(error.to_string())
}

fn map_client_error(error: ClientError, path: &str) -> FsError {
    match error {
        ClientError::Protocol(error) => map_protocol_error(error, path),
        ClientError::Io(error) => FsError::Io(error.to_string()),
        ClientError::Closed => FsError::Io("server connection closed".to_string()),
        ClientError::Timeout => FsError::Io("server request timed out".to_string()),
        ClientError::Malformed(message) => FsError::Io(message),
    }
}

pub(crate) fn map_protocol_error(error: ProtocolError, fallback_path: &str) -> FsError {
    let path = path_from_message(&error.message)
        .unwrap_or(fallback_path)
        .to_string();
    match error.code {
        ErrorCode::NotFound => FsError::NotFound(path),
        ErrorCode::AlreadyExists => FsError::Exists(path),
        ErrorCode::IsDirectory => FsError::IsDirectory(path),
        ErrorCode::NotADirectory => FsError::NotADirectory(path),
        ErrorCode::PermissionDenied => FsError::PermissionDenied(error.message),
        ErrorCode::InvalidParams => FsError::BadPath(path),
        ErrorCode::NotEmpty => FsError::NotEmpty(path),
        ErrorCode::TooLarge => FsError::TooLarge(path),
        ErrorCode::Conflict => match error.file_revision {
            Some(revision) => FsError::Conflict {
                current_etag: revision.current_etag,
                mtime: revision.mtime,
                size: revision.size,
            },
            // Protocol v1 servers predating structured file revisions.
            None => conflict_from_message(&error.message),
        },
        ErrorCode::Unsupported => FsError::Unsupported(
            error
                .message
                .strip_prefix("not supported: ")
                .unwrap_or(&error.message)
                .to_string(),
        ),
        _ => FsError::Io(error.message),
    }
}

/// Recover the path a server error message names, if it carries one.
fn path_from_message(message: &str) -> Option<&str> {
    const PREFIXES: &[&str] = &[
        "not found: ",
        "already exists: ",
        "is a directory: ",
        "not a directory: ",
        "file is too large: ",
        "directory is not empty: ",
        "invalid path: ",
    ];
    for prefix in PREFIXES {
        if let Some(path) = message.strip_prefix(prefix) {
            return Some(path);
        }
    }
    message
        .strip_prefix("file exceeds the ")
        .and_then(|rest| rest.split_once(" inline limit: "))
        .map(|(_, path)| path)
}

fn conflict_from_message(message: &str) -> FsError {
    match parse_conflict_details(message) {
        Some((current_etag, mtime, size)) => FsError::Conflict {
            current_etag,
            mtime,
            size,
        },
        None => FsError::Conflict {
            current_etag: message.to_string(),
            mtime: 0,
            size: 0,
        },
    }
}

/// Parse the `file changed on disk (etag ..., mtime ..., size ...)` message the
/// server formats for a stale write, so the editor receives the same conflict
/// revision fields as the local backend.
fn parse_conflict_details(message: &str) -> Option<(String, u64, u64)> {
    let rest = message.strip_prefix("file changed on disk (etag ")?;
    let rest = rest.strip_suffix(')')?;
    let (etag, rest) = rest.split_once(", mtime ")?;
    let (mtime, size) = rest.split_once(", size ")?;
    Some((etag.to_string(), mtime.parse().ok()?, size.parse().ok()?))
}

#[cfg(test)]
mod tests;
