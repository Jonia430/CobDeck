//! Local and Server workspace file operations.
//! Remote reads/writes always run off the UI thread. A local directory
//! listing also runs on the blocking pool; a local file read stays
//! synchronous because opening a file is short, while a local save is only
//! worth moving to a worker once the editor flow is ready for it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_channel::Receiver;
use cob_fs::{
    Cancellation, DeleteOutcome, Entry, EntryKind, FileContent, FindHit, FsError, LineEnding,
    Listing, TextEncoding, WriteResult,
};
use cob_search::SearchOptions;
use cob_server_client::Client;
use cob_server_core::NativeWorkspace;
mod git;
pub(crate) use git::RepoCommand;

use crate::runtime;
use crate::search_model::ContentFileRow;
use crate::server_backend::ServerFs;

/// Remote content hits plus the walk caps the local backend also reports.
#[derive(Default)]
pub(crate) struct RemoteContentResult {
    pub files: Vec<ContentFileRow>,
    pub truncated: bool,
    pub timed_out: bool,
}

/// File-name hits plus the walk caps the SEARCH panel reports.
#[derive(Default)]
pub(crate) struct NameSearchResult {
    pub hits: Vec<FindHit>,
    pub truncated: bool,
    pub timed_out: bool,
}

/// A result a synchronous backend can return immediately and an asynchronous
/// one delivers through a channel.
pub(crate) enum FsReply<T> {
    Ready(Result<T, FsError>),
    Pending(Receiver<Result<T, FsError>>),
}

/// Raw bytes and the content revision used to key a cached remote image.
pub(crate) struct RemoteImage {
    pub bytes: Vec<u8>,
    pub etag: String,
}

impl<T> FsReply<T> {
    /// Await either kind, so a caller is written once for both backends.
    pub(crate) async fn resolve(self) -> Result<T, FsError> {
        match self {
            Self::Ready(result) => result,
            Self::Pending(receiver) => receiver.recv().await.unwrap_or_else(|_| {
                Err(FsError::Io(
                    "the file operation ended without a result".to_string(),
                ))
            }),
        }
    }
}

#[derive(Clone)]
pub(crate) enum Backend {
    Local(NativeWorkspace),
    Server(ServerFs),
}

impl Backend {
    pub(crate) fn local(root: &Path) -> Result<Self, FsError> {
        NativeWorkspace::new(root).map(Self::Local)
    }

    /// Open one explicit local file that is outside the active workspace.
    ///
    /// The backend is rooted at the file's parent, so the editor keeps the
    /// usual containment checks for reloads and saves while the command
    /// palette can still address a file anywhere the user points it at.
    pub(crate) fn external_local_file(path: &Path) -> Result<(Self, String, FileContent), FsError> {
        let canonical = std::fs::canonicalize(path)
            .map_err(|_| FsError::NotFound(path.display().to_string()))?;
        if !canonical.is_file() {
            return Err(FsError::BadPath(path.display().to_string()));
        }
        let parent = canonical
            .parent()
            .ok_or_else(|| FsError::BadPath(canonical.display().to_string()))?
            .to_path_buf();
        let backend_path = canonical
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| FsError::BadPath(canonical.display().to_string()))?
            .to_string();
        let backend = Self::local(&parent)?;
        let content = match backend.read_file(&backend_path) {
            FsReply::Ready(result) => result?,
            FsReply::Pending(_) => {
                return Err(FsError::Unsupported(
                    "local file read returned asynchronously".to_string(),
                ));
            }
        };
        let mut content = content;
        content.path = canonical.to_string_lossy().into_owned();
        content.abs_path = canonical;
        content.root = Some(parent);
        Ok((backend, backend_path, content))
    }

    /// Check whether an absolute remote path names a readable file. This runs
    /// on the SSH runtime so the command palette can probe a path outside the
    /// active workspace without blocking the render thread.
    pub(crate) async fn remote_absolute_file_exists(client: Arc<Client>, absolute: &str) -> bool {
        let Ok((parent, name)) = split_remote_absolute(absolute) else {
            return false;
        };
        let Ok(fs) = ServerFs::open(client, &parent).await else {
            return false;
        };
        matches!(fs.stat(&name).resolve().await, Ok(entry) if entry.kind == EntryKind::File)
    }

    /// Open one explicit remote file outside the active workspace. The
    /// returned backend is rooted at the file's parent, mirroring
    /// [`Self::external_local_file`], so reload and save keep the usual
    /// containment checks.
    pub(crate) async fn external_remote_file(
        client: Arc<Client>,
        absolute: &str,
    ) -> Result<(Self, String, FileContent), FsError> {
        let (parent, name) = split_remote_absolute(absolute)?;
        let fs = ServerFs::open(client, &parent).await?;
        let root = fs.root().to_string();
        let mut content = fs.read_file(&name).resolve().await?;
        let canonical = remote_abs_path(&root, &name);
        content.path = canonical.clone();
        content.abs_path = PathBuf::from(canonical);
        content.root = None;
        Ok((Self::Server(fs), name, content))
    }

    pub(crate) fn is_remote(&self) -> bool {
        matches!(self, Self::Server(_))
    }

    /// The `cobdeck-server` filesystem when this backend drives one.
    pub(crate) fn server(&self) -> Option<&ServerFs> {
        match self {
            Self::Local(_) => None,
            Self::Server(fs) => Some(fs),
        }
    }

    /// List one directory. Even a local listing runs on the blocking pool:
    /// a large or cold directory on a slow disk would otherwise stall the UI
    /// thread while the FILES tree loads.
    pub(crate) fn list(&self, path: &str, show_hidden: bool) -> FsReply<Listing> {
        match self {
            Self::Local(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                blocking(move || fs.list(&path, show_hidden))
            }
            Self::Server(fs) => fs.list(path, show_hidden),
        }
    }

    pub(crate) fn read_file(&self, path: &str) -> FsReply<FileContent> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.read_file(path)),
            Self::Server(fs) => fs.read_file(path),
        }
    }

    /// Raw bytes and etag for a remote image preview. Local images already
    /// have a readable absolute path and do not use this path.
    pub(crate) fn read_remote_image(&self, path: &str) -> FsReply<RemoteImage> {
        match self {
            Self::Local(_) => FsReply::Ready(Err(FsError::Unsupported(
                "local images are read from their absolute path".to_string(),
            ))),
            Self::Server(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move {
                    fs.read_bytes(&path)
                        .resolve()
                        .await
                        .map(|file| RemoteImage {
                            bytes: file.bytes,
                            etag: file.etag,
                        })
                })
            }
        }
    }

    pub(crate) fn write_file_encoded(
        &self,
        path: &str,
        text: &str,
        encoding: TextEncoding,
        eol: LineEnding,
        expected_etag: Option<&str>,
        force: bool,
    ) -> FsReply<WriteResult> {
        match self {
            Self::Local(fs) => FsReply::Ready(
                fs.write_file_encoded(path, text, encoding, eol, expected_etag, force)
                    .inspect(|_| fs.invalidate_search(&[path.to_owned()])),
            ),
            Self::Server(fs) => {
                fs.write_file_encoded(path, text, encoding, eol, expected_etag, force)
            }
        }
    }

    pub(crate) fn stat(&self, path: &str) -> FsReply<Entry> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.stat(path)),
            Self::Server(fs) => fs.stat(path),
        }
    }

    /// Whether an entry exists, without requiring metadata for a missing
    /// destination. Copy naming probes an absent candidate and only needs to
    /// distinguish it from an existing entry.
    pub(crate) fn exists(&self, path: &str) -> FsReply<bool> {
        match self {
            Self::Local(fs) => FsReply::Ready(match fs.stat(path) {
                Ok(_) => Ok(true),
                Err(FsError::NotFound(_)) => Ok(false),
                Err(error) => Err(error),
            }),
            Self::Server(fs) => fs.exists(path),
        }
    }

    /// Both hosts search a workspace-local path index.
    pub(crate) fn find_names(
        &self,
        query: &str,
        options: SearchOptions,
        timeout: Duration,
        cancel: Option<Cancellation>,
    ) -> FsReply<NameSearchResult> {
        match self {
            Self::Local(fs) => {
                let index = fs.search_index();
                let mut options = options;
                options.timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
                let query = query.to_owned();
                blocking(move || {
                    index
                        .find(&query, &options, cancel.as_ref())
                        .map(|result| NameSearchResult {
                            hits: result.hits,
                            truncated: result.truncated,
                            timed_out: result.timed_out,
                        })
                        .map_err(|error| FsError::Io(error.to_string()))
                })
            }
            Self::Server(fs) => fs.find_names(query, options, timeout, cancel),
        }
    }

    /// Whether a delete can offer undo: the local system trash, or a server
    /// workspace whose host moves entries to its system trash.
    pub(crate) fn can_recycle(&self) -> bool {
        match self {
            Self::Local(fs) => fs.can_recycle(),
            Self::Server(_) => true,
        }
    }

    pub(crate) fn create_file(&self, path: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(
                fs.create_file(path)
                    .map(|_| ())
                    .inspect(|_| fs.invalidate_search(&[path.to_owned()])),
            ),
            Self::Server(fs) => fs.create_file(path),
        }
    }

    pub(crate) fn create_dir(&self, path: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(
                fs.create_dir(path)
                    .map(|_| ())
                    .inspect(|_| fs.invalidate_search(&[path.to_owned()])),
            ),
            Self::Server(fs) => fs.create_dir(path),
        }
    }

    pub(crate) fn rename(&self, from: &str, to: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(
                fs.rename(from, to)
                    .inspect(|_| fs.invalidate_search(&[from.to_owned(), to.to_owned()])),
            ),
            Self::Server(fs) => fs.rename(from, to),
        }
    }

    pub(crate) fn copy(&self, from: &str, to: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(
                fs.copy(from, to)
                    .inspect(|_| fs.invalidate_search(&[to.to_owned()])),
            ),
            Self::Server(fs) => fs.copy(from, to),
        }
    }

    /// Delete one entry, preferring the system trash on a local backend and
    /// the server host's trash on a `Server` backend.
    pub(crate) fn delete(
        &self,
        path: &str,
        recursive: bool,
        trash: bool,
    ) -> FsReply<DeleteOutcome> {
        match self {
            Self::Local(fs) => {
                let path = path.to_string();
                if trash {
                    if fs.can_recycle() {
                        FsReply::Ready(
                            fs.delete_to_trash(&path)
                                .inspect(|_| fs.invalidate_search(&[path.clone()])),
                        )
                    } else {
                        // Never turn a requested recycle into a silent
                        // permanent delete; the caller asks again.
                        FsReply::Ready(Err(FsError::Unsupported(
                            "the system trash is not writable".to_string(),
                        )))
                    }
                } else {
                    FsReply::Ready(
                        fs.delete(&path, recursive)
                            .inspect(|_| fs.invalidate_search(&[path.clone()]))
                            .map(|()| DeleteOutcome::Permanent),
                    )
                }
            }
            Self::Server(fs) => fs.delete(path, recursive, trash),
        }
    }

    /// Restore the most recently trashed copy of `path` from the local or
    /// server host's system trash.
    pub(crate) fn restore_trash(&self, path: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(
                fs.restore_from_trash(path)
                    .inspect(|_| fs.invalidate_search(&[path.to_owned()])),
            ),
            Self::Server(fs) => fs.restore_trash(path),
        }
    }

    /// Read and verify matches on the host that owns the workspace.
    pub(crate) fn search_content(
        &self,
        query: &str,
        options: SearchOptions,
        timeout: Duration,
        cancel: Option<Cancellation>,
    ) -> FsReply<RemoteContentResult> {
        match self {
            Self::Local(fs) => {
                let index = fs.search_index();
                let query = query.to_owned();
                let mut options = options;
                options.timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
                blocking(move || {
                    let result = index
                        .search(&query, &options, cancel.as_ref())
                        .map_err(|e| FsError::Io(e.to_string()))?;
                    Ok(RemoteContentResult {
                        files: crate::search_model::group_search_hits(result.hits),
                        truncated: result.truncated,
                        timed_out: result.timed_out,
                    })
                })
            }
            Self::Server(fs) => fs.search_content(query, options, timeout, cancel),
        }
    }
}

/// Run one synchronous local operation on the blocking pool.
fn blocking<T, F>(work: F) -> FsReply<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, FsError> + Send + 'static,
{
    let (tx, rx) = async_channel::bounded(1);
    let _ = runtime::runtime().spawn_blocking(move || {
        let _ = tx.send_blocking(work());
    });
    FsReply::Pending(rx)
}

/// Run one remote future on the SSH runtime and return its channel.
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

/// Absolute POSIX path for a workspace-relative remote entry. Only display
/// and the image cache name use it, so it keeps the server's slash form.
pub(crate) fn remote_abs_path(root: &str, relative: &str) -> String {
    if relative.is_empty() {
        root.to_string()
    } else if root.ends_with('/') {
        format!("{root}{relative}")
    } else {
        format!("{root}/{relative}")
    }
}

/// Split a normalized absolute remote file path into its parent directory and
/// final name.
fn split_remote_absolute(path: &str) -> Result<(String, String), FsError> {
    if !path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\0')
        || path.chars().any(char::is_control)
    {
        return Err(FsError::BadPath(path.to_string()));
    }
    let (parent, name) = path
        .rsplit_once('/')
        .ok_or_else(|| FsError::BadPath(path.to_string()))?;
    if name.is_empty() || name == "." || name == ".." {
        return Err(FsError::BadPath(path.to_string()));
    }
    let parent = if parent.is_empty() {
        "/".to_string()
    } else {
        parent.to_string()
    };
    Ok((parent, name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use cob_server_protocol::{
        ClientMessage, ErrorCode, FileBytes as ProtocolFileBytes, FileEntry as ProtocolFileEntry,
        FileKind, FilePathParams, METHOD_FILES_READ_BYTES, METHOD_FILES_RESTORE_TRASH,
        METHOD_FILES_STAT, METHOD_WORKSPACE_OPEN, OpenWorkspaceParams, OperationResult,
        PROTOCOL_VERSION, PlatformInfo, ProtocolError, RestoreTrashParams, ServerMessage,
        WorkspaceInfo, decode, encode, encode_file_bytes,
    };
    use serde_json::Value;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "cobdeck-backend-{name}-{}-{nanos}",
            std::process::id(),
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[tokio::test]
    async fn local_search_uses_pending_backend_replies_for_both_modes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("example.txt"), "needle here").unwrap();
        let backend = Backend::local(dir.path()).unwrap();
        let timeout = Duration::from_secs(5);
        let names = backend.find_names("example", SearchOptions::default(), timeout, None);
        let content = backend.search_content("needle", SearchOptions::default(), timeout, None);
        assert!(matches!(&names, FsReply::Pending(_)));
        assert!(matches!(&content, FsReply::Pending(_)));
        assert_eq!(names.resolve().await.unwrap().hits.len(), 1);
        assert_eq!(content.resolve().await.unwrap().files.len(), 1);
    }

    #[test]
    fn an_external_file_keeps_save_and_reload_inside_its_parent() {
        let root = temp_dir("external-file");
        let file = root.join("outside.txt");
        std::fs::write(&file, "before\n").unwrap();

        let (backend, backend_path, content) = Backend::external_local_file(&file).unwrap();
        assert_eq!(backend_path, "outside.txt");
        assert_eq!(content.text, "before\n");
        assert_eq!(
            content.path,
            std::fs::canonicalize(&file).unwrap().display().to_string()
        );

        let result = match backend.write_file_encoded(
            &backend_path,
            "after\n",
            content.encoding,
            content.eol,
            Some(&content.etag),
            false,
        ) {
            FsReply::Ready(result) => result,
            FsReply::Pending(_) => panic!("a local write must complete synchronously"),
        };
        assert!(result.is_ok());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "after\n");

        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn exists_distinguishes_present_and_missing_local_entries() {
        let root = temp_dir("exists");
        std::fs::write(root.join("present.txt"), "present\n").unwrap();
        let backend = Backend::local(&root).unwrap();

        let present = match backend.exists("present.txt") {
            FsReply::Ready(result) => result.unwrap(),
            FsReply::Pending(_) => panic!("a local existence check must complete synchronously"),
        };
        let missing = match backend.exists("missing.txt") {
            FsReply::Ready(result) => result.unwrap(),
            FsReply::Pending(_) => panic!("a local existence check must complete synchronously"),
        };
        assert!(present);
        assert!(!missing);

        std::fs::remove_file(root.join("present.txt")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn absolute_remote_paths_split_into_parent_and_name() {
        assert_eq!(
            split_remote_absolute("/srv/app/main.rs").unwrap(),
            ("/srv/app".to_string(), "main.rs".to_string())
        );
        assert_eq!(
            split_remote_absolute("/main.rs").unwrap(),
            ("/".to_string(), "main.rs".to_string())
        );
        assert!(split_remote_absolute("relative.txt").is_err());
        assert!(split_remote_absolute("/srv/app/").is_err());
    }

    const SERVER_WS: &str = "ws-backend";
    const SERVER_ROOT: &str = "/srv/project";

    async fn read_frame<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Option<Vec<u8>> {
        let mut frame = Vec::new();
        let read = reader.read_until(b'\n', &mut frame).await.unwrap();
        if read == 0 {
            return None;
        }
        while matches!(frame.last(), Some(b'\n' | b'\r')) {
            frame.pop();
        }
        Some(frame)
    }

    async fn write_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, message: &ServerMessage) {
        let mut bytes = encode(message).unwrap();
        bytes.push(b'\n');
        writer.write_all(&bytes).await.unwrap();
        writer.flush().await.unwrap();
    }

    async fn scripted_backend_server(
        stream: DuplexStream,
        requests: Arc<Mutex<Vec<(String, Value)>>>,
    ) {
        let (read_half, mut write_half) = tokio::io::split(stream);
        let mut reader = BufReader::new(read_half);
        let hello = read_frame(&mut reader).await.expect("hello frame");
        match decode::<ClientMessage>(&hello).unwrap() {
            ClientMessage::Hello {
                protocol_version, ..
            } => assert_eq!(protocol_version, PROTOCOL_VERSION),
            other => panic!("expected Hello, got {other:?}"),
        }
        write_frame(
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
        while let Some(frame) = read_frame(&mut reader).await {
            match decode::<ClientMessage>(&frame).unwrap() {
                ClientMessage::Request { id, method, params } => {
                    requests
                        .lock()
                        .unwrap()
                        .push((method.clone(), params.clone()));
                    let reply = match method.as_str() {
                        METHOD_WORKSPACE_OPEN => {
                            let params: OpenWorkspaceParams =
                                serde_json::from_value(params).unwrap();
                            assert_eq!(params.root, SERVER_ROOT);
                            ServerMessage::response_ok(
                                id,
                                serde_json::to_value(WorkspaceInfo {
                                    id: SERVER_WS.into(),
                                    root: SERVER_ROOT.into(),
                                    name: "project".into(),
                                    generation: 1,
                                })
                                .unwrap(),
                            )
                        }
                        METHOD_FILES_STAT => {
                            let params: FilePathParams = serde_json::from_value(params).unwrap();
                            assert_eq!(params.workspace_id, SERVER_WS);
                            if params.path == "missing.txt" {
                                ServerMessage::response_err(
                                    id,
                                    ProtocolError::new(
                                        ErrorCode::NotFound,
                                        "not found: missing.txt",
                                    ),
                                )
                            } else {
                                ServerMessage::response_ok(
                                    id,
                                    serde_json::to_value(ProtocolFileEntry {
                                        name: "note.txt".into(),
                                        path: params.path,
                                        kind: FileKind::File,
                                        size: Some(5),
                                        mtime: Some(7),
                                        has_children: false,
                                    })
                                    .unwrap(),
                                )
                            }
                        }
                        METHOD_FILES_READ_BYTES => {
                            let params: FilePathParams = serde_json::from_value(params).unwrap();
                            assert_eq!(params.workspace_id, SERVER_WS);
                            ServerMessage::response_ok(
                                id,
                                serde_json::to_value(ProtocolFileBytes {
                                    workspace_id: params.workspace_id,
                                    path: params.path,
                                    etag: "image-etag".into(),
                                    mtime: 42,
                                    size: 4,
                                    data: encode_file_bytes(b"\x89PNG"),
                                })
                                .unwrap(),
                            )
                        }
                        METHOD_FILES_RESTORE_TRASH => {
                            let params: RestoreTrashParams =
                                serde_json::from_value(params).unwrap();
                            assert_eq!(params.workspace_id, SERVER_WS);
                            ServerMessage::response_ok(
                                id,
                                serde_json::to_value(OperationResult::ok()).unwrap(),
                            )
                        }
                        _ => ServerMessage::response_err(
                            id,
                            ProtocolError::new(
                                ErrorCode::UnknownMethod,
                                format!("unknown method {method}"),
                            ),
                        ),
                    };
                    write_frame(&mut write_half, &reply).await;
                }
                ClientMessage::Ping { id } => {
                    write_frame(&mut write_half, &ServerMessage::Pong { id }).await;
                }
                ClientMessage::Pong { .. } | ClientMessage::Cancel { .. } => {}
                ClientMessage::Goodbye => break,
                ClientMessage::Hello { .. } => panic!("duplicate hello"),
            }
        }
    }

    async fn open_backend_server() -> (Backend, Arc<Mutex<Vec<(String, Value)>>>) {
        use cob_server_client::Client;

        let (client_side, server_side) = tokio::io::duplex(64 * 1024);
        let requests = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn(scripted_backend_server(server_side, requests.clone()));
        let (client, welcome) =
            Client::connect(client_side, cob_server_client::ClientIdentity::default())
                .await
                .unwrap();
        assert_eq!(welcome.protocol_version, PROTOCOL_VERSION);
        let fs = ServerFs::open(Arc::new(client), SERVER_ROOT).await.unwrap();
        (Backend::Server(fs), requests)
    }

    #[tokio::test]
    async fn absolute_probe_opens_parent_and_stats_only_the_file_name() {
        let (backend, requests) = open_backend_server().await;
        let client = backend.server().unwrap().client();
        assert!(
            Backend::remote_absolute_file_exists(client.clone(), "/srv/project/note.txt").await
        );
        assert!(!Backend::remote_absolute_file_exists(client, "/srv/project/missing.txt").await);
        let recorded = requests.lock().unwrap();
        assert_eq!(recorded[1].0, METHOD_WORKSPACE_OPEN);
        assert_eq!(recorded[2].0, METHOD_FILES_STAT);
        assert_eq!(recorded[2].1["path"], "note.txt");
    }

    #[tokio::test]
    async fn server_backend_is_remote_and_uses_server_trash() {
        let (backend, requests) = open_backend_server().await;
        assert!(backend.is_remote());
        assert!(backend.server().is_some());
        assert!(backend.can_recycle());

        backend.restore_trash("note.txt").resolve().await.unwrap();

        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].0, METHOD_WORKSPACE_OPEN);
        assert_eq!(recorded[1].0, METHOD_FILES_RESTORE_TRASH);
        let params: RestoreTrashParams = serde_json::from_value(recorded[1].1.clone()).unwrap();
        assert_eq!(params.workspace_id, SERVER_WS);
        assert_eq!(params.path, "note.txt");
    }

    #[tokio::test]
    async fn server_backend_forwards_exists_and_image_bytes() {
        let (backend, requests) = open_backend_server().await;
        assert!(backend.exists("note.txt").resolve().await.unwrap());
        assert!(!backend.exists("missing.txt").resolve().await.unwrap());

        let image = backend
            .read_remote_image("preview.bin")
            .resolve()
            .await
            .unwrap();
        assert_eq!(image.bytes, b"\x89PNG");
        assert_eq!(image.etag, "image-etag");

        let recorded = requests.lock().unwrap();
        let stat_paths: Vec<String> = recorded
            .iter()
            .filter(|(method, _)| method == METHOD_FILES_STAT)
            .map(|(_, params)| {
                serde_json::from_value::<FilePathParams>(params.clone())
                    .unwrap()
                    .path
            })
            .collect();
        assert_eq!(
            stat_paths,
            vec!["note.txt".to_string(), "missing.txt".to_string()]
        );
        let bytes_params = recorded
            .iter()
            .find(|(method, _)| method == METHOD_FILES_READ_BYTES)
            .map(|(_, params)| serde_json::from_value::<FilePathParams>(params.clone()).unwrap())
            .expect("read_bytes request");
        assert_eq!(bytes_params.workspace_id, SERVER_WS);
        assert_eq!(bytes_params.path, "preview.bin");
    }
}
