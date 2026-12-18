//! Desktop adapter for the workspace file RPCs of `cobdeck-server`.
//!
//! The server is the authority for remote workspace files. This module only
//! translates between the desktop `cob-fs` model and the protocol DTOs and
//! returns results through [`FsReply`], mirroring the local/SFTP backends so a
//! later change can dispatch one more backend variant without moving file
//! logic into the UI. `Backend` itself still exposes only `Local` and
//! `Remote`.

use std::path::PathBuf;
use std::sync::Arc;

use cob_fs::{
    DeleteOutcome, Entry, EntryKind, FileBytes as FsFileBytes, FileContent as FsFileContent,
    FsError, LineEnding as FsLineEnding, Listing, TextEncoding as FsTextEncoding, WriteResult,
};
use cob_server_bootstrap::{
    BootstrapError, ServerInstall, ServerTarget, SshServerTransport, ensure_server,
    open_stdio_stream,
};
use cob_server_client::{Client, ClientError, ClientIdentity};
use cob_server_protocol::{
    CreateFileParams, CreateKind, DeleteFileParams, ErrorCode, FileBytes as ProtocolFileBytes,
    FileContent as ProtocolFileContent, FileEntry as ProtocolFileEntry, FileKind, FileListing,
    FilePathParams, FileWriteResult, LineEnding as ProtocolLineEnding, ListFilesParams,
    METHOD_FILES_COPY, METHOD_FILES_CREATE, METHOD_FILES_DELETE, METHOD_FILES_LIST,
    METHOD_FILES_READ, METHOD_FILES_READ_BYTES, METHOD_FILES_RENAME, METHOD_FILES_STAT,
    METHOD_FILES_WRITE, METHOD_WORKSPACE_OPEN, OpenWorkspaceParams, OperationResult, ProtocolError,
    TextEncoding as ProtocolTextEncoding, TransferFileParams, WorkspaceInfo, WriteFileParams,
    decode_file_bytes,
};
use cob_ssh::SshControl;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::backend::{FsReply, remote_abs_path};
use crate::runtime;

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

    /// Adopt a workspace the caller already opened (for example after a
    /// `workspace.open` issued for another subsystem).
    pub(crate) fn from_workspace(client: Arc<Client>, workspace: WorkspaceInfo) -> Self {
        Self { client, workspace }
    }

    /// Bootstrap, launch and handshake a server over SSH, then open `root`.
    ///
    /// `ensure_server` installs or verifies the matching server binary,
    /// `open_stdio_stream` attaches the long-lived exec stream, and the
    /// returned adapter owns the handshaken client for future RPCs.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn open_via_ssh(
        control: &SshControl,
        root: &str,
        home: &str,
        version: &str,
        server_binary: &[u8],
        expected_target: Option<ServerTarget>,
        identity: ClientIdentity,
    ) -> Result<(Self, ServerInstall), FsError> {
        let transport = SshServerTransport::new(control);
        let install = ensure_server(&transport, home, version, server_binary, expected_target)
            .await
            .map_err(map_bootstrap_error)?;
        let stream = open_stdio_stream(control, &install)
            .await
            .map_err(map_bootstrap_error)?;
        let (client, _welcome) = Client::connect(stream, identity)
            .await
            .map_err(|error| map_client_error(error, root))?;
        let adapter = Self::open(Arc::new(client), root).await?;
        Ok((adapter, install))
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

    pub(crate) fn list(&self, path: &str, show_hidden: bool) -> FsReply<Listing> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let listing: FileListing = backend
                .request(
                    METHOD_FILES_LIST,
                    &ListFilesParams {
                        workspace_id: backend.workspace.id.clone(),
                        path: path.clone(),
                        show_hidden,
                    },
                    &path,
                )
                .await?;
            Ok(listing_from_protocol(&backend.workspace.root, listing))
        })
    }

    pub(crate) fn stat(&self, path: &str) -> FsReply<Entry> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let entry: ProtocolFileEntry = backend
                .request(
                    METHOD_FILES_STAT,
                    &FilePathParams {
                        workspace_id: backend.workspace.id.clone(),
                        path: path.clone(),
                    },
                    &path,
                )
                .await?;
            Ok(entry_from_protocol(&backend.workspace.root, entry))
        })
    }

    /// Whether an entry exists, treating a server `not_found` reply as
    /// `false` just like the local and SFTP backends.
    pub(crate) fn exists(&self, path: &str) -> FsReply<bool> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let result: Result<ProtocolFileEntry, FsError> = backend
                .request(
                    METHOD_FILES_STAT,
                    &FilePathParams {
                        workspace_id: backend.workspace.id.clone(),
                        path: path.clone(),
                    },
                    &path,
                )
                .await;
            match result {
                Ok(_) => Ok(true),
                Err(FsError::NotFound(_)) => Ok(false),
                Err(error) => Err(error),
            }
        })
    }

    pub(crate) fn read_file(&self, path: &str) -> FsReply<FsFileContent> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let content: ProtocolFileContent = backend
                .request(
                    METHOD_FILES_READ,
                    &FilePathParams {
                        workspace_id: backend.workspace.id.clone(),
                        path: path.clone(),
                    },
                    &path,
                )
                .await?;
            Ok(content_from_protocol(&backend.workspace.root, content))
        })
    }

    pub(crate) fn read_bytes(&self, path: &str) -> FsReply<FsFileBytes> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let raw: ProtocolFileBytes = backend
                .request(
                    METHOD_FILES_READ_BYTES,
                    &FilePathParams {
                        workspace_id: backend.workspace.id.clone(),
                        path: path.clone(),
                    },
                    &path,
                )
                .await?;
            file_bytes_from_protocol(raw)
        })
    }

    pub(crate) fn write_file_encoded(
        &self,
        path: &str,
        text: &str,
        encoding: FsTextEncoding,
        eol: FsLineEnding,
        expected_etag: Option<&str>,
        force: bool,
    ) -> FsReply<WriteResult> {
        let backend = self.clone();
        let path = path.to_string();
        let text = text.to_string();
        let expected_etag = expected_etag.map(str::to_string);
        pending(async move {
            let params = WriteFileParams {
                workspace_id: backend.workspace.id.clone(),
                path: path.clone(),
                text,
                encoding: Some(encoding_to_protocol(encoding)),
                eol: Some(eol_to_protocol(eol)),
                expected_etag,
                force,
                idempotency_key: None,
            };
            let written: FileWriteResult =
                backend.request(METHOD_FILES_WRITE, &params, &path).await?;
            Ok(write_result_from_protocol(written))
        })
    }

    pub(crate) fn create_file(&self, path: &str) -> FsReply<()> {
        self.create(path, CreateKind::File)
    }

    pub(crate) fn create_dir(&self, path: &str) -> FsReply<()> {
        self.create(path, CreateKind::Dir)
    }

    fn create(&self, path: &str, kind: CreateKind) -> FsReply<()> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let params = CreateFileParams {
                workspace_id: backend.workspace.id.clone(),
                path: path.clone(),
                kind,
                idempotency_key: None,
            };
            let _entry: ProtocolFileEntry =
                backend.request(METHOD_FILES_CREATE, &params, &path).await?;
            Ok(())
        })
    }

    pub(crate) fn rename(&self, from: &str, to: &str) -> FsReply<()> {
        let backend = self.clone();
        let from = from.to_string();
        let to = to.to_string();
        pending(async move {
            let params = TransferFileParams {
                workspace_id: backend.workspace.id.clone(),
                from,
                to: to.clone(),
                idempotency_key: None,
            };
            let result: OperationResult =
                backend.request(METHOD_FILES_RENAME, &params, &to).await?;
            ensure_operation(result, "rename")
        })
    }

    pub(crate) fn copy(&self, from: &str, to: &str) -> FsReply<()> {
        let backend = self.clone();
        let from = from.to_string();
        let to = to.to_string();
        pending(async move {
            let params = TransferFileParams {
                workspace_id: backend.workspace.id.clone(),
                from,
                to: to.clone(),
                idempotency_key: None,
            };
            let result: OperationResult = backend.request(METHOD_FILES_COPY, &params, &to).await?;
            ensure_operation(result, "copy")
        })
    }

    /// Delete one entry. The server has no recycle bin, so `_trash` is ignored
    /// and the outcome is always [`DeleteOutcome::Permanent`], matching the
    /// SFTP backend.
    pub(crate) fn delete(
        &self,
        path: &str,
        recursive: bool,
        _trash: bool,
    ) -> FsReply<DeleteOutcome> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let params = DeleteFileParams {
                workspace_id: backend.workspace.id.clone(),
                path: path.clone(),
                recursive,
                idempotency_key: None,
            };
            let result: OperationResult =
                backend.request(METHOD_FILES_DELETE, &params, &path).await?;
            ensure_operation(result, "delete")?;
            Ok(DeleteOutcome::Permanent)
        })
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

fn listing_from_protocol(root: &str, listing: FileListing) -> Listing {
    let abs_path = PathBuf::from(remote_abs_path(root, &listing.path));
    Listing {
        path: listing.path,
        abs_path,
        entries: listing
            .entries
            .into_iter()
            .map(|entry| entry_from_protocol(root, entry))
            .collect(),
        truncated: listing.truncated,
    }
}

fn entry_from_protocol(root: &str, entry: ProtocolFileEntry) -> Entry {
    let abs_path = PathBuf::from(remote_abs_path(root, &entry.path));
    Entry {
        name: entry.name,
        path: entry.path,
        abs_path,
        kind: entry_kind_from_protocol(entry.kind),
        size: entry.size,
        mtime: entry.mtime,
        has_children: entry.has_children,
    }
}

fn content_from_protocol(root: &str, content: ProtocolFileContent) -> FsFileContent {
    let abs_path = PathBuf::from(remote_abs_path(root, &content.path));
    FsFileContent {
        path: content.path,
        abs_path,
        // Server paths are not local workspace paths; containment and image
        // resolution must never treat them as one.
        root: None,
        text: content.text,
        etag: content.etag,
        mtime: content.mtime,
        size: content.size,
        language: content.language,
        binary: content.binary,
        image: content.image,
        truncated: content.truncated,
        line_count: content.line_count,
        encoding: encoding_from_protocol(content.encoding),
        eol: eol_from_protocol(content.eol),
    }
}

fn file_bytes_from_protocol(raw: ProtocolFileBytes) -> Result<FsFileBytes, FsError> {
    let bytes = decode_file_bytes(&raw.data).map_err(|error| FsError::Io(error.message))?;
    Ok(FsFileBytes {
        path: raw.path,
        bytes,
        etag: raw.etag,
        mtime: raw.mtime,
        size: raw.size,
    })
}

fn write_result_from_protocol(written: FileWriteResult) -> WriteResult {
    WriteResult {
        etag: written.etag,
        mtime: written.mtime,
        size: written.size,
        line_count: written.line_count,
    }
}

fn ensure_operation(result: OperationResult, operation: &str) -> Result<(), FsError> {
    if result.ok {
        Ok(())
    } else {
        Err(FsError::Io(format!("server did not complete {operation}")))
    }
}

fn entry_kind_from_protocol(kind: FileKind) -> EntryKind {
    match kind {
        FileKind::File => EntryKind::File,
        FileKind::Dir => EntryKind::Dir,
        FileKind::Symlink => EntryKind::Symlink,
        FileKind::Other => EntryKind::Other,
    }
}

fn encoding_from_protocol(encoding: ProtocolTextEncoding) -> FsTextEncoding {
    match encoding {
        ProtocolTextEncoding::Utf8 => FsTextEncoding::Utf8,
        ProtocolTextEncoding::Utf8Bom => FsTextEncoding::Utf8Bom,
        ProtocolTextEncoding::Utf16Le => FsTextEncoding::Utf16Le,
        ProtocolTextEncoding::Utf16Be => FsTextEncoding::Utf16Be,
    }
}

fn encoding_to_protocol(encoding: FsTextEncoding) -> ProtocolTextEncoding {
    match encoding {
        FsTextEncoding::Utf8 => ProtocolTextEncoding::Utf8,
        FsTextEncoding::Utf8Bom => ProtocolTextEncoding::Utf8Bom,
        FsTextEncoding::Utf16Le => ProtocolTextEncoding::Utf16Le,
        FsTextEncoding::Utf16Be => ProtocolTextEncoding::Utf16Be,
    }
}

fn eol_from_protocol(eol: ProtocolLineEnding) -> FsLineEnding {
    match eol {
        ProtocolLineEnding::Lf => FsLineEnding::Lf,
        ProtocolLineEnding::Crlf => FsLineEnding::Crlf,
        ProtocolLineEnding::Cr => FsLineEnding::Cr,
    }
}

fn eol_to_protocol(eol: FsLineEnding) -> ProtocolLineEnding {
    match eol {
        FsLineEnding::Lf => ProtocolLineEnding::Lf,
        FsLineEnding::Crlf => ProtocolLineEnding::Crlf,
        FsLineEnding::Cr => ProtocolLineEnding::Cr,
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

fn map_protocol_error(error: ProtocolError, fallback_path: &str) -> FsError {
    let path = path_from_message(&error.message)
        .unwrap_or(fallback_path)
        .to_string();
    match error.code {
        ErrorCode::NotFound => FsError::NotFound(path),
        ErrorCode::AlreadyExists => FsError::Exists(path),
        ErrorCode::IsDirectory => FsError::IsDirectory(path),
        ErrorCode::NotADirectory | ErrorCode::InvalidParams => FsError::BadPath(path),
        ErrorCode::NotEmpty => FsError::NotEmpty(path),
        ErrorCode::TooLarge => FsError::TooLarge(path),
        ErrorCode::Conflict => conflict_from_message(&error.message),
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
/// revision fields as the local and SFTP backends.
fn parse_conflict_details(message: &str) -> Option<(String, u64, u64)> {
    let rest = message.strip_prefix("file changed on disk (etag ")?;
    let rest = rest.strip_suffix(')')?;
    let (etag, rest) = rest.split_once(", mtime ")?;
    let (mtime, size) = rest.split_once(", size ")?;
    Some((etag.to_string(), mtime.parse().ok()?, size.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use cob_server_protocol::{
        ClientMessage, PROTOCOL_VERSION, PlatformInfo, ServerMessage, decode, encode,
        encode_file_bytes,
    };
    use serde_json::Value;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
    use tokio::task::JoinHandle;

    const WORKSPACE_ID: &str = "ws-7";
    const WORKSPACE_ROOT: &str = "/srv/project";

    type RequestLog = Arc<Mutex<Vec<(String, Value)>>>;

    #[test]
    fn encoding_and_line_ending_round_trip() {
        for encoding in [
            FsTextEncoding::Utf8,
            FsTextEncoding::Utf8Bom,
            FsTextEncoding::Utf16Le,
            FsTextEncoding::Utf16Be,
        ] {
            assert_eq!(
                encoding_from_protocol(encoding_to_protocol(encoding)),
                encoding
            );
        }
        for eol in [FsLineEnding::Lf, FsLineEnding::Crlf, FsLineEnding::Cr] {
            assert_eq!(eol_from_protocol(eol_to_protocol(eol)), eol);
        }
    }

    #[test]
    fn file_kinds_cover_every_protocol_variant() {
        assert_eq!(entry_kind_from_protocol(FileKind::File), EntryKind::File);
        assert_eq!(entry_kind_from_protocol(FileKind::Dir), EntryKind::Dir);
        assert_eq!(
            entry_kind_from_protocol(FileKind::Symlink),
            EntryKind::Symlink
        );
        assert_eq!(entry_kind_from_protocol(FileKind::Other), EntryKind::Other);
    }

    #[test]
    fn listing_conversion_builds_workspace_absolute_paths() {
        let listing = listing_from_protocol(
            WORKSPACE_ROOT,
            FileListing {
                workspace_id: WORKSPACE_ID.into(),
                path: "src".into(),
                entries: vec![
                    ProtocolFileEntry {
                        name: "lib.rs".into(),
                        path: "src/lib.rs".into(),
                        kind: FileKind::File,
                        size: Some(12),
                        mtime: Some(34),
                        has_children: false,
                    },
                    ProtocolFileEntry {
                        name: "nested".into(),
                        path: "src/nested".into(),
                        kind: FileKind::Dir,
                        size: None,
                        mtime: None,
                        has_children: true,
                    },
                ],
                truncated: true,
            },
        );
        assert_eq!(listing.path, "src");
        assert_eq!(listing.abs_path, PathBuf::from("/srv/project/src"));
        assert!(listing.truncated);
        assert_eq!(listing.entries.len(), 2);
        assert_eq!(
            listing.entries[0].abs_path,
            PathBuf::from("/srv/project/src/lib.rs")
        );
        assert_eq!(listing.entries[0].kind, EntryKind::File);
        assert_eq!(listing.entries[0].size, Some(12));
        assert_eq!(listing.entries[0].mtime, Some(34));
        assert_eq!(
            listing.entries[1].abs_path,
            PathBuf::from("/srv/project/src/nested")
        );
        assert_eq!(listing.entries[1].kind, EntryKind::Dir);
        assert!(listing.entries[1].has_children);
    }

    #[test]
    fn content_conversion_preserves_metadata_and_clears_local_root() {
        let content = content_from_protocol(
            WORKSPACE_ROOT,
            ProtocolFileContent {
                workspace_id: WORKSPACE_ID.into(),
                path: "src/main.rs".into(),
                etag: "etag-1".into(),
                mtime: 1700,
                size: 14,
                language: "rust".into(),
                binary: false,
                image: false,
                truncated: false,
                line_count: 2,
                encoding: ProtocolTextEncoding::Utf16Be,
                eol: ProtocolLineEnding::Cr,
                text: "fn main() {\r}\r".into(),
            },
        );
        assert_eq!(content.path, "src/main.rs");
        assert_eq!(content.abs_path, PathBuf::from("/srv/project/src/main.rs"));
        assert!(content.root.is_none());
        assert_eq!(content.etag, "etag-1");
        assert_eq!(content.mtime, 1700);
        assert_eq!(content.size, 14);
        assert_eq!(content.language, "rust");
        assert!(!content.binary);
        assert!(!content.image);
        assert!(!content.truncated);
        assert_eq!(content.line_count, 2);
        assert_eq!(content.encoding, FsTextEncoding::Utf16Be);
        assert_eq!(content.eol, FsLineEnding::Cr);
        assert_eq!(content.text, "fn main() {\r}\r");
    }

    #[test]
    fn read_bytes_decodes_base64_and_rejects_invalid_payload() {
        let payload = [0u8, 0xff, b'd', b'a', b't', b'a', b'\n'];
        let raw = file_bytes_from_protocol(ProtocolFileBytes {
            workspace_id: WORKSPACE_ID.into(),
            path: "blob.bin".into(),
            etag: "raw-etag".into(),
            mtime: 42,
            size: payload.len() as u64,
            data: encode_file_bytes(&payload),
        })
        .unwrap();
        assert_eq!(raw.path, "blob.bin");
        assert_eq!(raw.bytes, payload);
        assert_eq!(raw.etag, "raw-etag");
        assert_eq!(raw.mtime, 42);
        assert_eq!(raw.size, payload.len() as u64);

        let invalid = file_bytes_from_protocol(ProtocolFileBytes {
            workspace_id: WORKSPACE_ID.into(),
            path: "bad.bin".into(),
            etag: "bad".into(),
            mtime: 0,
            size: 3,
            data: "not-base64!!".into(),
        });
        match invalid {
            Err(FsError::Io(message)) => assert!(message.contains("base64")),
            other => panic!("expected Io error, got {other:?}"),
        }
    }

    #[test]
    fn protocol_errors_map_to_fs_errors_with_paths() {
        let bad_path = map_protocol_error(
            ProtocolError::new(ErrorCode::NotFound, "not found: src/a.rs"),
            "fallback",
        );
        assert!(matches!(bad_path, FsError::NotFound(path) if path == "src/a.rs"));

        let exists = map_protocol_error(
            ProtocolError::new(ErrorCode::AlreadyExists, "already exists: out.txt"),
            "fallback",
        );
        assert!(matches!(exists, FsError::Exists(path) if path == "out.txt"));

        let directory = map_protocol_error(
            ProtocolError::new(ErrorCode::IsDirectory, "is a directory: src"),
            "fallback",
        );
        assert!(matches!(directory, FsError::IsDirectory(path) if path == "src"));

        let not_empty = map_protocol_error(
            ProtocolError::new(ErrorCode::NotEmpty, "directory is not empty: docs"),
            "fallback",
        );
        assert!(matches!(not_empty, FsError::NotEmpty(path) if path == "docs"));

        let too_large = map_protocol_error(
            ProtocolError::new(
                ErrorCode::TooLarge,
                "file exceeds the 8388608-byte inline limit: big.bin",
            ),
            "fallback",
        );
        assert!(matches!(too_large, FsError::TooLarge(path) if path == "big.bin"));

        let invalid = map_protocol_error(
            ProtocolError::new(ErrorCode::InvalidParams, "invalid path: ../outside"),
            "fallback",
        );
        assert!(matches!(invalid, FsError::BadPath(path) if path == "../outside"));

        let fallback = map_protocol_error(
            ProtocolError::new(ErrorCode::InvalidParams, "workspace root is empty"),
            WORKSPACE_ROOT,
        );
        assert!(matches!(fallback, FsError::BadPath(path) if path == WORKSPACE_ROOT));

        let unsupported = map_protocol_error(
            ProtocolError::new(
                ErrorCode::Unsupported,
                "not supported: copying symlink link.txt",
            ),
            "fallback",
        );
        assert!(
            matches!(unsupported, FsError::Unsupported(op) if op == "copying symlink link.txt")
        );

        for code in [
            ErrorCode::PermissionDenied,
            ErrorCode::Cancelled,
            ErrorCode::Internal,
            ErrorCode::NotARepository,
            ErrorCode::UnknownMethod,
        ] {
            let message = format!("failure for {:?}", code);
            let error = map_protocol_error(ProtocolError::new(code, message.clone()), "fallback");
            match error {
                FsError::Io(text) => assert_eq!(text, message),
                other => panic!("expected Io for {code:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn conflict_errors_recover_the_current_revision() {
        let conflict = map_protocol_error(
            ProtocolError::new(
                ErrorCode::Conflict,
                "file changed on disk (etag 1700-10-abc123, mtime 1700, size 10)",
            )
            .retryable(),
            "note.txt",
        );
        match conflict {
            FsError::Conflict {
                current_etag,
                mtime,
                size,
            } => {
                assert_eq!(current_etag, "1700-10-abc123");
                assert_eq!(mtime, 1700);
                assert_eq!(size, 10);
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        let unparsed = map_protocol_error(
            ProtocolError::new(ErrorCode::Conflict, "non-fast-forward"),
            "note.txt",
        );
        match unparsed {
            FsError::Conflict {
                current_etag,
                mtime,
                size,
            } => {
                assert_eq!(current_etag, "non-fast-forward");
                assert_eq!(mtime, 0);
                assert_eq!(size, 0);
            }
            other => panic!("expected Conflict, got {other:?}"),
        }
    }

    #[test]
    fn client_errors_map_to_io_failures() {
        for error in [
            ClientError::Closed,
            ClientError::Timeout,
            ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "pipe gone",
            )),
            ClientError::Malformed("invalid files.list result".into()),
        ] {
            let expected = error.to_string();
            match map_client_error(error, "note.txt") {
                FsError::Io(message) => assert!(!message.is_empty(), "{expected}"),
                other => panic!("expected Io, got {other:?}"),
            }
        }
    }

    #[test]
    fn rejected_operation_result_is_an_error() {
        assert!(ensure_operation(OperationResult::ok(), "copy").is_ok());
        match ensure_operation(OperationResult { ok: false }, "copy") {
            Err(FsError::Io(message)) => assert!(message.contains("copy")),
            other => panic!("expected Io, got {other:?}"),
        }
    }

    fn to_value<T: Serialize>(value: T) -> Result<Value, ProtocolError> {
        serde_json::to_value(value)
            .map_err(|error| ProtocolError::new(ErrorCode::Internal, error.to_string()))
    }

    fn child_path(dir: &str, name: &str) -> String {
        if dir.is_empty() {
            name.to_string()
        } else {
            format!("{}/{name}", dir.trim_end_matches('/'))
        }
    }

    fn handle_request(
        method: &str,
        params: Value,
        requests: &RequestLog,
    ) -> Result<Value, ProtocolError> {
        requests
            .lock()
            .unwrap()
            .push((method.to_string(), params.clone()));
        match method {
            METHOD_WORKSPACE_OPEN => {
                let params: OpenWorkspaceParams = serde_json::from_value(params).unwrap();
                if params.root == "/missing" {
                    return Err(ProtocolError::new(
                        ErrorCode::NotFound,
                        "not found: /missing",
                    ));
                }
                assert_eq!(params.root, WORKSPACE_ROOT);
                to_value(WorkspaceInfo {
                    id: WORKSPACE_ID.into(),
                    root: WORKSPACE_ROOT.into(),
                    name: "project".into(),
                    generation: 4,
                })
            }
            METHOD_FILES_LIST => {
                let params: ListFilesParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                if params.path == "missing" {
                    return Err(ProtocolError::new(
                        ErrorCode::NotFound,
                        "not found: missing",
                    ));
                }
                let truncated = params.path == "truncated";
                let entries = vec![
                    ProtocolFileEntry {
                        name: "src".into(),
                        path: child_path(&params.path, "src"),
                        kind: FileKind::Dir,
                        size: None,
                        mtime: Some(100),
                        has_children: true,
                    },
                    ProtocolFileEntry {
                        name: "note.txt".into(),
                        path: child_path(&params.path, "note.txt"),
                        kind: FileKind::File,
                        size: Some(6),
                        mtime: Some(123),
                        has_children: false,
                    },
                ];
                to_value(FileListing {
                    workspace_id: params.workspace_id,
                    path: params.path,
                    entries,
                    truncated,
                })
            }
            METHOD_FILES_STAT => {
                let params: FilePathParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                if params.path == "missing" {
                    return Err(ProtocolError::new(
                        ErrorCode::NotFound,
                        "not found: missing",
                    ));
                }
                if params.path == "src" {
                    return to_value(ProtocolFileEntry {
                        name: "src".into(),
                        path: "src".into(),
                        kind: FileKind::Dir,
                        size: None,
                        mtime: Some(100),
                        has_children: true,
                    });
                }
                let name = params
                    .path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&params.path)
                    .to_string();
                to_value(ProtocolFileEntry {
                    name,
                    path: params.path,
                    kind: FileKind::File,
                    size: Some(6),
                    mtime: Some(123),
                    has_children: false,
                })
            }
            METHOD_FILES_READ => {
                let params: FilePathParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                if params.path == "missing" {
                    return Err(ProtocolError::new(
                        ErrorCode::NotFound,
                        "not found: missing",
                    ));
                }
                if params.path == "dir" {
                    return Err(ProtocolError::new(
                        ErrorCode::IsDirectory,
                        "is a directory: dir",
                    ));
                }
                let text = "fn main() {\n}\n";
                to_value(ProtocolFileContent {
                    workspace_id: params.workspace_id,
                    path: params.path,
                    etag: "1700-13-abcdef123456".into(),
                    mtime: 1700,
                    size: text.len() as u64,
                    language: "rust".into(),
                    binary: false,
                    image: false,
                    truncated: false,
                    line_count: 2,
                    encoding: ProtocolTextEncoding::Utf16Le,
                    eol: ProtocolLineEnding::Crlf,
                    text: text.into(),
                })
            }
            METHOD_FILES_READ_BYTES => {
                let params: FilePathParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                if params.path == "missing.bin" {
                    return Err(ProtocolError::new(
                        ErrorCode::NotFound,
                        "not found: missing.bin",
                    ));
                }
                if params.path == "big.bin" {
                    return Err(ProtocolError::new(
                        ErrorCode::TooLarge,
                        "file exceeds the 8388608-byte inline limit: big.bin",
                    ));
                }
                if params.path == "bad.bin" {
                    return to_value(ProtocolFileBytes {
                        workspace_id: params.workspace_id,
                        path: params.path,
                        etag: "bad-etag".into(),
                        mtime: 1,
                        size: 3,
                        data: "not-base64!!".into(),
                    });
                }
                let bytes = b"\x00\xffdata\n";
                to_value(ProtocolFileBytes {
                    workspace_id: params.workspace_id,
                    path: params.path,
                    etag: "raw-etag".into(),
                    mtime: 42,
                    size: bytes.len() as u64,
                    data: encode_file_bytes(bytes),
                })
            }
            METHOD_FILES_WRITE => {
                let params: WriteFileParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                if params.path == "stale.txt" {
                    return Err(ProtocolError::new(
                        ErrorCode::Conflict,
                        "file changed on disk (etag cur-etag, mtime 99, size 7)",
                    )
                    .retryable());
                }
                let size = params.text.len() as u64;
                let line_count = params.text.lines().count().max(1);
                to_value(FileWriteResult {
                    workspace_id: params.workspace_id,
                    path: params.path,
                    etag: "written-etag".into(),
                    mtime: 2000,
                    size,
                    line_count,
                })
            }
            METHOD_FILES_CREATE => {
                let params: CreateFileParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                if params.path == "taken" {
                    return Err(ProtocolError::new(
                        ErrorCode::AlreadyExists,
                        "already exists: taken",
                    ));
                }
                let name = params
                    .path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&params.path)
                    .to_string();
                let (kind, size) = match params.kind {
                    CreateKind::File => (FileKind::File, Some(0)),
                    CreateKind::Dir => (FileKind::Dir, None),
                };
                to_value(ProtocolFileEntry {
                    name,
                    path: params.path,
                    kind,
                    size,
                    mtime: Some(300),
                    has_children: false,
                })
            }
            METHOD_FILES_RENAME | METHOD_FILES_COPY => {
                let params: TransferFileParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                if params.from == "missing" {
                    return Err(ProtocolError::new(
                        ErrorCode::NotFound,
                        "not found: missing",
                    ));
                }
                if params.to == "taken" {
                    return Err(ProtocolError::new(
                        ErrorCode::AlreadyExists,
                        "already exists: taken",
                    ));
                }
                to_value(OperationResult::ok())
            }
            METHOD_FILES_DELETE => {
                let params: DeleteFileParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                if params.path == "dir" && !params.recursive {
                    return Err(ProtocolError::new(
                        ErrorCode::NotEmpty,
                        "directory is not empty: dir",
                    ));
                }
                if params.path == "missing" {
                    return Err(ProtocolError::new(
                        ErrorCode::NotFound,
                        "not found: missing",
                    ));
                }
                to_value(OperationResult::ok())
            }
            _ => Err(ProtocolError::new(
                ErrorCode::UnknownMethod,
                format!("unknown method {method}"),
            )),
        }
    }

    async fn read_wire<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Option<Vec<u8>> {
        let mut frame = Vec::new();
        let read = reader.read_until(b'\n', &mut frame).await.unwrap();
        if read == 0 {
            return None;
        }
        if frame.last() == Some(&b'\n') {
            frame.pop();
        }
        if frame.last() == Some(&b'\r') {
            frame.pop();
        }
        Some(frame)
    }

    async fn send_message<W: AsyncWriteExt + Unpin>(writer: &mut W, message: &ServerMessage) {
        let mut bytes = encode(message).unwrap();
        bytes.push(b'\n');
        writer.write_all(&bytes).await.unwrap();
        writer.flush().await.unwrap();
    }

    async fn scripted_server(stream: DuplexStream, requests: RequestLog) {
        let (read_half, mut write_half) = tokio::io::split(stream);
        let mut reader = BufReader::new(read_half);
        let hello = read_wire(&mut reader).await.expect("hello frame");
        match decode::<ClientMessage>(&hello).unwrap() {
            ClientMessage::Hello {
                protocol_version, ..
            } => assert_eq!(protocol_version, PROTOCOL_VERSION),
            other => panic!("expected Hello, got {other:?}"),
        }
        send_message(
            &mut write_half,
            &ServerMessage::Welcome {
                protocol_version: PROTOCOL_VERSION,
                server_version: "0.2.4".into(),
                platform: PlatformInfo {
                    os: "linux".into(),
                    arch: "x86_64".into(),
                },
                capabilities: vec!["files".into(), "workspace".into()],
                heartbeat_interval_ms: 15_000,
            },
        )
        .await;
        while let Some(frame) = read_wire(&mut reader).await {
            match decode::<ClientMessage>(&frame).unwrap() {
                ClientMessage::Request { id, method, params } => {
                    let reply = match handle_request(&method, params, &requests) {
                        Ok(result) => ServerMessage::response_ok(id, result),
                        Err(error) => ServerMessage::response_err(id, error),
                    };
                    send_message(&mut write_half, &reply).await;
                }
                ClientMessage::Ping { id } => {
                    send_message(&mut write_half, &ServerMessage::Pong { id }).await;
                }
                ClientMessage::Pong { .. } | ClientMessage::Cancel { .. } => {}
                ClientMessage::Goodbye => break,
                ClientMessage::Hello { .. } => panic!("duplicate hello"),
            }
        }
    }

    async fn open_test_fs() -> (ServerFs, RequestLog, JoinHandle<()>) {
        let (client_side, server_side) = duplex(256 * 1024);
        let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
        let server = tokio::spawn(scripted_server(server_side, requests.clone()));
        let (client, welcome) = Client::connect(client_side, ClientIdentity::default())
            .await
            .unwrap();
        assert_eq!(welcome.protocol_version, PROTOCOL_VERSION);
        let fs = ServerFs::open(Arc::new(client), WORKSPACE_ROOT)
            .await
            .unwrap();
        (fs, requests, server)
    }

    fn last_params(requests: &RequestLog, method: &str) -> Value {
        let requests = requests.lock().unwrap();
        requests
            .iter()
            .rev()
            .find(|(name, _)| name == method)
            .map(|(_, params)| params.clone())
            .unwrap_or_else(|| panic!("no request recorded for {method}"))
    }

    #[tokio::test]
    async fn open_list_and_stat_round_trip() {
        let (fs, requests, _server) = open_test_fs().await;
        assert_eq!(fs.workspace().id, WORKSPACE_ID);
        assert_eq!(fs.root(), WORKSPACE_ROOT);
        let open: OpenWorkspaceParams =
            serde_json::from_value(last_params(&requests, METHOD_WORKSPACE_OPEN)).unwrap();
        assert_eq!(open.root, WORKSPACE_ROOT);

        let listing = fs.list("", false).resolve().await.unwrap();
        assert_eq!(listing.path, "");
        assert_eq!(listing.abs_path, PathBuf::from(WORKSPACE_ROOT));
        assert_eq!(listing.entries.len(), 2);
        assert_eq!(listing.entries[0].name, "src");
        assert_eq!(listing.entries[0].kind, EntryKind::Dir);
        assert_eq!(
            listing.entries[0].abs_path,
            PathBuf::from("/srv/project/src")
        );
        assert!(listing.entries[0].has_children);
        assert_eq!(listing.entries[1].name, "note.txt");
        assert_eq!(listing.entries[1].path, "note.txt");
        assert_eq!(listing.entries[1].size, Some(6));
        assert_eq!(
            listing.entries[1].abs_path,
            PathBuf::from("/srv/project/note.txt")
        );
        assert!(!listing.truncated);
        let list_params: ListFilesParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_LIST)).unwrap();
        assert_eq!(list_params.workspace_id, WORKSPACE_ID);
        assert_eq!(list_params.path, "");
        assert!(!list_params.show_hidden);

        let sub = fs.list("src", true).resolve().await.unwrap();
        assert_eq!(sub.path, "src");
        assert_eq!(sub.abs_path, PathBuf::from("/srv/project/src"));
        assert_eq!(sub.entries[0].path, "src/src");
        assert_eq!(sub.entries[1].path, "src/note.txt");
        let list_params: ListFilesParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_LIST)).unwrap();
        assert_eq!(list_params.path, "src");
        assert!(list_params.show_hidden);

        let truncated = fs.list("truncated", false).resolve().await.unwrap();
        assert!(truncated.truncated);

        let stat = fs.stat("note.txt").resolve().await.unwrap();
        assert_eq!(stat.name, "note.txt");
        assert_eq!(stat.path, "note.txt");
        assert_eq!(stat.abs_path, PathBuf::from("/srv/project/note.txt"));
        assert_eq!(stat.kind, EntryKind::File);
        assert_eq!(stat.size, Some(6));
        assert_eq!(stat.mtime, Some(123));
        assert!(!stat.has_children);
        let stat_params: FilePathParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_STAT)).unwrap();
        assert_eq!(stat_params.workspace_id, WORKSPACE_ID);
        assert_eq!(stat_params.path, "note.txt");

        let dir = fs.stat("src").resolve().await.unwrap();
        assert_eq!(dir.kind, EntryKind::Dir);
        assert!(dir.has_children);

        assert!(fs.exists("note.txt").resolve().await.unwrap());
        assert!(!fs.exists("missing").resolve().await.unwrap());
        let missing = fs.stat("missing").resolve().await.unwrap_err();
        assert!(matches!(missing, FsError::NotFound(path) if path == "missing"));
        let missing_list = fs.list("missing", false).resolve().await.unwrap_err();
        assert!(matches!(missing_list, FsError::NotFound(path) if path == "missing"));
    }

    #[tokio::test]
    async fn open_reports_missing_root_as_not_found() {
        let (client_side, server_side) = duplex(64 * 1024);
        let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
        let _server = tokio::spawn(scripted_server(server_side, requests));
        let (client, _welcome) = Client::connect(client_side, ClientIdentity::default())
            .await
            .unwrap();
        let error = ServerFs::open(Arc::new(client), "/missing")
            .await
            .err()
            .unwrap();
        assert!(matches!(error, FsError::NotFound(path) if path == "/missing"));
    }

    #[tokio::test]
    async fn read_and_write_round_trip() {
        let (fs, requests, _server) = open_test_fs().await;

        let content = fs.read_file("src/main.rs").resolve().await.unwrap();
        assert_eq!(content.path, "src/main.rs");
        assert_eq!(content.abs_path, PathBuf::from("/srv/project/src/main.rs"));
        assert!(content.root.is_none());
        assert_eq!(content.text, "fn main() {\n}\n");
        assert_eq!(content.etag, "1700-13-abcdef123456");
        assert_eq!(content.mtime, 1700);
        assert_eq!(content.size, 14);
        assert_eq!(content.language, "rust");
        assert!(!content.binary);
        assert!(!content.image);
        assert!(!content.truncated);
        assert_eq!(content.line_count, 2);
        assert_eq!(content.encoding, FsTextEncoding::Utf16Le);
        assert_eq!(content.eol, FsLineEnding::Crlf);
        let read_params: FilePathParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_READ)).unwrap();
        assert_eq!(read_params.workspace_id, WORKSPACE_ID);
        assert_eq!(read_params.path, "src/main.rs");

        let written = fs
            .write_file_encoded(
                "note.txt",
                "one\ntwo\n",
                FsTextEncoding::Utf8Bom,
                FsLineEnding::Crlf,
                Some("old-etag"),
                false,
            )
            .resolve()
            .await
            .unwrap();
        assert_eq!(written.etag, "written-etag");
        assert_eq!(written.mtime, 2000);
        assert_eq!(written.size, 8);
        assert_eq!(written.line_count, 2);
        let write_params: WriteFileParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_WRITE)).unwrap();
        assert_eq!(write_params.workspace_id, WORKSPACE_ID);
        assert_eq!(write_params.path, "note.txt");
        assert_eq!(write_params.text, "one\ntwo\n");
        assert_eq!(write_params.encoding, Some(ProtocolTextEncoding::Utf8Bom));
        assert_eq!(write_params.eol, Some(ProtocolLineEnding::Crlf));
        assert_eq!(write_params.expected_etag.as_deref(), Some("old-etag"));
        assert!(!write_params.force);
        assert_eq!(write_params.idempotency_key, None);

        let forced = fs
            .write_file_encoded(
                "note.txt",
                "x",
                FsTextEncoding::Utf16Be,
                FsLineEnding::Cr,
                None,
                true,
            )
            .resolve()
            .await
            .unwrap();
        assert_eq!(forced.line_count, 1);
        let write_params: WriteFileParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_WRITE)).unwrap();
        assert_eq!(write_params.encoding, Some(ProtocolTextEncoding::Utf16Be));
        assert_eq!(write_params.eol, Some(ProtocolLineEnding::Cr));
        assert_eq!(write_params.expected_etag, None);
        assert!(write_params.force);

        let conflict = fs
            .write_file_encoded(
                "stale.txt",
                "x",
                FsTextEncoding::Utf8,
                FsLineEnding::Lf,
                Some("old"),
                false,
            )
            .resolve()
            .await
            .unwrap_err();
        match conflict {
            FsError::Conflict {
                current_etag,
                mtime,
                size,
            } => {
                assert_eq!(current_etag, "cur-etag");
                assert_eq!(mtime, 99);
                assert_eq!(size, 7);
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        let directory = fs.read_file("dir").resolve().await.unwrap_err();
        assert!(matches!(directory, FsError::IsDirectory(path) if path == "dir"));
        let missing = fs.read_file("missing").resolve().await.unwrap_err();
        assert!(matches!(missing, FsError::NotFound(path) if path == "missing"));
    }

    #[tokio::test]
    async fn read_bytes_create_rename_copy_and_delete_round_trip() {
        let (fs, requests, _server) = open_test_fs().await;

        let raw = fs.read_bytes("blob.bin").resolve().await.unwrap();
        assert_eq!(raw.path, "blob.bin");
        assert_eq!(raw.bytes, b"\x00\xffdata\n");
        assert_eq!(raw.etag, "raw-etag");
        assert_eq!(raw.mtime, 42);
        assert_eq!(raw.size, 7);
        let raw_params: FilePathParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_READ_BYTES)).unwrap();
        assert_eq!(raw_params.workspace_id, WORKSPACE_ID);
        assert_eq!(raw_params.path, "blob.bin");

        let too_large = fs.read_bytes("big.bin").resolve().await.unwrap_err();
        assert!(matches!(too_large, FsError::TooLarge(path) if path == "big.bin"));
        let invalid = fs.read_bytes("bad.bin").resolve().await.unwrap_err();
        match invalid {
            FsError::Io(message) => assert!(message.contains("base64")),
            other => panic!("expected Io error, got {other:?}"),
        }
        let missing = fs.read_bytes("missing.bin").resolve().await.unwrap_err();
        assert!(matches!(missing, FsError::NotFound(path) if path == "missing.bin"));

        fs.create_file("notes.txt").resolve().await.unwrap();
        let create: CreateFileParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_CREATE)).unwrap();
        assert_eq!(create.workspace_id, WORKSPACE_ID);
        assert_eq!(create.path, "notes.txt");
        assert_eq!(create.kind, CreateKind::File);
        assert_eq!(create.idempotency_key, None);

        fs.create_dir("docs").resolve().await.unwrap();
        let create: CreateFileParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_CREATE)).unwrap();
        assert_eq!(create.path, "docs");
        assert_eq!(create.kind, CreateKind::Dir);

        let exists = fs.create_file("taken").resolve().await.unwrap_err();
        assert!(matches!(exists, FsError::Exists(path) if path == "taken"));

        fs.rename("notes.txt", "docs/notes.txt")
            .resolve()
            .await
            .unwrap();
        let rename: TransferFileParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_RENAME)).unwrap();
        assert_eq!(rename.workspace_id, WORKSPACE_ID);
        assert_eq!(rename.from, "notes.txt");
        assert_eq!(rename.to, "docs/notes.txt");
        assert_eq!(rename.idempotency_key, None);
        let missing = fs.rename("missing", "x").resolve().await.unwrap_err();
        assert!(matches!(missing, FsError::NotFound(path) if path == "missing"));
        let taken = fs.rename("notes.txt", "taken").resolve().await.unwrap_err();
        assert!(matches!(taken, FsError::Exists(path) if path == "taken"));

        fs.copy("docs/notes.txt", "docs/copy.txt")
            .resolve()
            .await
            .unwrap();
        let copy: TransferFileParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_COPY)).unwrap();
        assert_eq!(copy.workspace_id, WORKSPACE_ID);
        assert_eq!(copy.from, "docs/notes.txt");
        assert_eq!(copy.to, "docs/copy.txt");
        assert_eq!(copy.idempotency_key, None);
        let missing = fs.copy("missing", "x").resolve().await.unwrap_err();
        assert!(matches!(missing, FsError::NotFound(path) if path == "missing"));

        assert_eq!(
            fs.delete("docs", true, false).resolve().await.unwrap(),
            DeleteOutcome::Permanent
        );
        let delete: DeleteFileParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DELETE)).unwrap();
        assert_eq!(delete.workspace_id, WORKSPACE_ID);
        assert_eq!(delete.path, "docs");
        assert!(delete.recursive);
        assert_eq!(delete.idempotency_key, None);

        let not_empty = fs.delete("dir", false, true).resolve().await.unwrap_err();
        assert!(matches!(not_empty, FsError::NotEmpty(path) if path == "dir"));
        let delete: DeleteFileParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DELETE)).unwrap();
        assert_eq!(delete.path, "dir");
        assert!(!delete.recursive);

        assert_eq!(
            fs.delete("file.txt", false, true).resolve().await.unwrap(),
            DeleteOutcome::Permanent
        );
        let missing = fs
            .delete("missing", true, false)
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(missing, FsError::NotFound(path) if path == "missing"));
    }
}
