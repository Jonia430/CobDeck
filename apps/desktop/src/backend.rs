//! UI adapters shared by local IPC and SSH. All workspace operations run on Server.
use async_channel::Receiver;
use cob_fs::{EntryKind, FileContent, FindHit, FsError};
use cob_server_client::Client;
use std::path::{Path, PathBuf};
use std::sync::Arc;
mod git;
use crate::search_model::ContentFileRow;
pub(crate) use crate::server_backend::ServerFs as Backend;
pub(crate) use git::RepoCommand;

/// Content hits and server walk limits.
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

/// Validation errors can be returned immediately. RPC replies arrive on a channel.
pub(crate) enum FsReply<T> {
    Ready(Result<T, FsError>),
    Pending(Receiver<Result<T, FsError>>),
}

impl<T> FsReply<T> {
    #[cfg(test)]
    pub(crate) fn fixture(self) -> T {
        match self {
            Self::Ready(result) => result.unwrap(),
            Self::Pending(rx) => rx.recv_blocking().unwrap().unwrap(),
        }
    }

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

impl Backend {
    /// Host locality controls UI affordances, never the implementation of IO.
    pub(crate) fn is_remote(&self) -> bool {
        !self.client().is_local()
    }

    pub(crate) fn can_recycle(&self) -> bool {
        // The server never silently downgrades a trash request to permanent deletion.
        true
    }

    #[cfg(test)]
    pub(crate) fn local(root: &Path) -> Result<Self, FsError> {
        Self::fixture(crate::local_server::test_client(), root)
    }

    #[cfg(test)]
    pub(crate) fn fixture(client: Arc<Client>, root: &Path) -> Result<Self, FsError> {
        let root = root.to_string_lossy().into_owned();
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let _ = tx.send(Self::open(client, &root).await).await;
        });
        rx.recv_blocking().expect("open fixture workspace")
    }

    pub(crate) async fn absolute_file_exists(client: Arc<Client>, absolute: &str) -> bool {
        let Ok((fs, name)) = Self::file_parent(client, absolute).await else {
            return false;
        };
        matches!(fs.stat(&name).resolve().await, Ok(entry) if entry.kind == EntryKind::File)
    }

    pub(crate) async fn file_parent(
        client: Arc<Client>,
        absolute: &str,
    ) -> Result<(Self, String), FsError> {
        let (parent, name) = if client.is_local() {
            let path = Path::new(absolute);
            if !path.is_absolute() || absolute.contains('\0') {
                return Err(FsError::BadPath(absolute.into()));
            }
            let parent = path
                .parent()
                .and_then(Path::to_str)
                .ok_or_else(|| FsError::BadPath(absolute.into()))?;
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| FsError::BadPath(absolute.into()))?;
            (parent.to_owned(), name.to_owned())
        } else {
            split_remote_absolute(absolute)?
        };
        Ok((Self::open_parent(client, &parent).await?, name))
    }

    pub(crate) async fn external_file(
        client: Arc<Client>,
        absolute: &str,
    ) -> Result<(Self, String, FileContent), FsError> {
        let (fs, name) = Self::file_parent(client, absolute).await?;
        let mut content = fs.read_file(&name).resolve().await?;
        let canonical = if fs.is_remote() {
            PathBuf::from(remote_abs_path(fs.root(), &name))
        } else {
            Path::new(fs.root()).join(&name)
        };
        content.path = canonical.to_string_lossy().into_owned();
        content.abs_path = canonical;
        Ok((fs, name, content))
    }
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
    use crate::server_backend::ServerFs;
    use cob_search::SearchOptions;
    use std::sync::Mutex;
    use std::time::Duration;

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

    #[tokio::test]
    async fn an_external_file_keeps_save_and_reload_inside_its_parent() {
        let root = temp_dir("external-file");
        let file = root.join("outside.txt");
        std::fs::write(&file, "before\n").unwrap();

        let client = crate::local_server::test_client();
        let (backend, backend_path, content) =
            Backend::external_file(client.clone(), file.to_str().unwrap())
                .await
                .unwrap();
        assert!(client.attach_tree().await.unwrap().workspaces.is_empty());
        assert_eq!(backend_path, "outside.txt");
        assert_eq!(content.text, "before\n");
        assert_eq!(
            content.path,
            std::fs::canonicalize(&file).unwrap().display().to_string()
        );

        let result = backend
            .write_file_encoded(
                &backend_path,
                "after\n",
                content.encoding,
                content.eol,
                Some(&content.etag),
                false,
            )
            .resolve()
            .await;
        assert!(result.is_ok());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "after\n");

        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[tokio::test]
    async fn exists_distinguishes_present_and_missing_local_entries() {
        let root = temp_dir("exists");
        std::fs::write(root.join("present.txt"), "present\n").unwrap();
        let backend = Backend::local(&root).unwrap();

        let present = backend.exists("present.txt").resolve().await.unwrap();
        let missing = backend.exists("missing.txt").resolve().await.unwrap();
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
        (fs, requests)
    }

    #[tokio::test]
    async fn absolute_probe_opens_parent_and_stats_only_the_file_name() {
        let (backend, requests) = open_backend_server().await;
        let client = backend.client();
        assert!(Backend::absolute_file_exists(client.clone(), "/srv/project/note.txt").await);
        assert!(!Backend::absolute_file_exists(client, "/srv/project/missing.txt").await);
        let recorded = requests.lock().unwrap();
        assert_eq!(recorded[1].0, METHOD_WORKSPACE_OPEN);
        assert_eq!(recorded[2].0, METHOD_FILES_STAT);
        assert_eq!(recorded[2].1["path"], "note.txt");
    }

    #[tokio::test]
    async fn server_backend_is_remote_and_uses_server_trash() {
        let (backend, requests) = open_backend_server().await;
        assert!(backend.is_remote());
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

        let image = backend.read_bytes("preview.bin").resolve().await.unwrap();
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
