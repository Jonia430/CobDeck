//! Desktop adapter for the workspace file, search and Git RPCs of
//! `cobdeck-server`.
//!
//! The server is the authority for remote workspace files. This module only
//! translates between the desktop `cob-fs`/`cob-search` models and the
//! protocol DTOs and returns results through [`FsReply`], mirroring the
//! local/SFTP backends so a later change can dispatch one more backend variant
//! without moving file logic into the UI. `Backend` itself still exposes only
//! `Local` and `Remote`.
//!
//! Search cancellation is client-side only: the desktop protocol client has
//! no public per-request cancel call, and the server runs `files.search` /
//! `files.find` synchronously without observing protocol `Cancel`. A cancelled
//! search therefore stops waiting immediately, but the server-side walk keeps
//! running until it finishes or its own `timeout_ms` expires; its late reply
//! is discarded.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cob_fs::{
    Cancellation, DeleteOutcome, Entry, EntryKind, FileBytes as FsFileBytes,
    FileContent as FsFileContent, FindHit, FsError, LineEnding as FsLineEnding, Listing,
    TextEncoding as FsTextEncoding, WriteResult,
};
use cob_search::SearchOptions;
use cob_search::plan::RemoteContentHit;
use cob_server_bootstrap::{
    BootstrapError, ServerInstall, ServerTarget, SshServerTransport, ensure_server,
    open_stdio_stream,
};
use cob_server_client::{Client, ClientError, ClientIdentity};
use cob_server_protocol::{
    CreateFileParams, CreateKind, DeleteFileParams, ErrorCode, FileBytes as ProtocolFileBytes,
    FileContent as ProtocolFileContent, FileEntry as ProtocolFileEntry, FileFindHit, FileKind,
    FileListing, FilePathParams, FileSearchHit, FileWriteResult, FilesFindParams, FilesFindResult,
    FilesSearchParams, FilesSearchResult, GitBranchesParams, GitBranchesResult, GitDiffParams,
    GitDiffResult, GitLogParams, GitLogResult, GitShowParams, GitShowResult, GitStatusParams,
    GitStatusResult, LineEnding as ProtocolLineEnding, ListFilesParams, METHOD_FILES_COPY,
    METHOD_FILES_CREATE, METHOD_FILES_DELETE, METHOD_FILES_FIND, METHOD_FILES_LIST,
    METHOD_FILES_READ, METHOD_FILES_READ_BYTES, METHOD_FILES_RENAME, METHOD_FILES_SEARCH,
    METHOD_FILES_STAT, METHOD_FILES_WRITE, METHOD_GIT_BRANCHES, METHOD_GIT_DIFF, METHOD_GIT_LOG,
    METHOD_GIT_SHOW, METHOD_GIT_STATUS, METHOD_WORKSPACE_OPEN, OpenWorkspaceParams,
    OperationResult, ProtocolError, SearchOptionsParams, TextEncoding as ProtocolTextEncoding,
    TransferFileParams, WorkspaceInfo, WriteFileParams, decode_file_bytes,
};
use cob_ssh::SshControl;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::backend::{FsReply, NameSearchResult, RemoteContentResult, remote_abs_path};
use crate::runtime;
use crate::search_model::group_remote_hits;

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

    /// File-name search through the server's `files.find` RPC.
    ///
    /// Covers the same outcome flags as the local/SFTP backends: a cancelled
    /// search returns an empty result, a client-side RPC timeout returns an
    /// empty result with `timed_out` set, and a server-returned `timed_out` /
    /// `truncated` flag is preserved. As noted in the module docs, cancel
    /// stops the wait but cannot abort the server-side walk.
    pub(crate) fn find_names(
        &self,
        query: &str,
        options: SearchOptions,
        timeout: Duration,
        cancel: Option<Cancellation>,
    ) -> FsReply<NameSearchResult> {
        let backend = self.clone();
        let query = query.to_string();
        pending(async move {
            if cancel.as_ref().is_some_and(|token| token.is_cancelled()) {
                return Ok(NameSearchResult::default());
            }
            let params = FilesFindParams {
                workspace_id: backend.workspace.id.clone(),
                query: query.clone(),
                options: search_options_to_protocol(options),
            };
            let request = request_typed_with_timeout::<_, FilesFindResult>(
                &backend.client,
                METHOD_FILES_FIND,
                &params,
                timeout,
            );
            match wait_for_request(request, cancel.as_ref()).await {
                None => Ok(NameSearchResult::default()),
                Some(Ok(result)) => Ok(name_search_result_from_protocol(result)),
                Some(Err(ClientError::Timeout)) => Ok(NameSearchResult {
                    timed_out: true,
                    ..NameSearchResult::default()
                }),
                Some(Err(error)) => Err(map_search_client_error(error, &query)),
            }
        })
    }

    /// Content search through the server's `files.search` RPC.
    ///
    /// Hits are grouped into the same [`ContentFileRow`] model as the remote
    /// grep backend, keeping first-seen file order and each file's line order.
    /// Cancellation and timeout semantics match [`Self::find_names`].
    ///
    /// [`ContentFileRow`]: crate::search_model::ContentFileRow
    pub(crate) fn search_content(
        &self,
        query: &str,
        options: SearchOptions,
        timeout: Duration,
        cancel: Option<Cancellation>,
    ) -> FsReply<RemoteContentResult> {
        let backend = self.clone();
        let query = query.to_string();
        pending(async move {
            if cancel.as_ref().is_some_and(|token| token.is_cancelled()) {
                return Ok(RemoteContentResult::default());
            }
            let params = FilesSearchParams {
                workspace_id: backend.workspace.id.clone(),
                query: query.clone(),
                options: search_options_to_protocol(options),
            };
            let request = request_typed_with_timeout::<_, FilesSearchResult>(
                &backend.client,
                METHOD_FILES_SEARCH,
                &params,
                timeout,
            );
            match wait_for_request(request, cancel.as_ref()).await {
                None => Ok(RemoteContentResult::default()),
                Some(Ok(result)) => Ok(remote_content_result_from_protocol(result)),
                Some(Err(ClientError::Timeout)) => Ok(RemoteContentResult {
                    timed_out: true,
                    ..RemoteContentResult::default()
                }),
                Some(Err(error)) => Err(map_search_client_error(error, &query)),
            }
        })
    }

    /// `git.status` for the bound workspace.
    pub(crate) fn git_status(&self) -> FsReply<GitStatusResult> {
        let backend = self.clone();
        pending(async move {
            backend
                .request(
                    METHOD_GIT_STATUS,
                    &GitStatusParams {
                        workspace_id: backend.workspace.id.clone(),
                    },
                    &backend.workspace.root,
                )
                .await
        })
    }

    /// `git.diff` for one workspace-relative path.
    pub(crate) fn git_diff(
        &self,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
    ) -> FsReply<GitDiffResult> {
        let backend = self.clone();
        let path = path.to_string();
        let orig_path = orig_path.map(str::to_string);
        pending(async move {
            let params = GitDiffParams {
                workspace_id: backend.workspace.id.clone(),
                path: path.clone(),
                orig_path,
                staged,
            };
            backend.request(METHOD_GIT_DIFF, &params, &path).await
        })
    }

    /// `git.log` limited to `limit` commits.
    pub(crate) fn git_log(&self, limit: u32) -> FsReply<GitLogResult> {
        let backend = self.clone();
        pending(async move {
            backend
                .request(
                    METHOD_GIT_LOG,
                    &GitLogParams {
                        workspace_id: backend.workspace.id.clone(),
                        limit,
                    },
                    &backend.workspace.root,
                )
                .await
        })
    }

    /// `git.show` for one revision.
    pub(crate) fn git_show(&self, revision: &str) -> FsReply<GitShowResult> {
        let backend = self.clone();
        let revision = revision.to_string();
        pending(async move {
            backend
                .request(
                    METHOD_GIT_SHOW,
                    &GitShowParams {
                        workspace_id: backend.workspace.id.clone(),
                        revision: revision.clone(),
                    },
                    &revision,
                )
                .await
        })
    }

    /// `git.branches` for the bound workspace.
    pub(crate) fn git_branches(&self) -> FsReply<GitBranchesResult> {
        let backend = self.clone();
        pending(async move {
            backend
                .request(
                    METHOD_GIT_BRANCHES,
                    &GitBranchesParams {
                        workspace_id: backend.workspace.id.clone(),
                    },
                    &backend.workspace.root,
                )
                .await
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

/// Send one typed RPC with an explicit client deadline. A timeout sends the
/// protocol `Cancel` message through the client, but server search handlers
/// are synchronous and do not observe it.
async fn request_typed_with_timeout<P: Serialize, R: DeserializeOwned>(
    client: &Client,
    method: &str,
    params: &P,
    timeout: Duration,
) -> Result<R, ClientError> {
    let params = serde_json::to_value(params)
        .map_err(|error| ClientError::Malformed(format!("invalid {method} params: {error}")))?;
    let value = client.request_with_timeout(method, params, timeout).await?;
    serde_json::from_value(value)
        .map_err(|error| ClientError::Malformed(format!("invalid {method} result: {error}")))
}

/// Await `future` while polling the cooperative cancellation token; returns
/// `None` as soon as the token is cancelled. The client protocol has no
/// public per-request cancel call, so dropping the future only stops the local
/// wait.
async fn wait_for_request<F: std::future::Future>(
    future: F,
    cancel: Option<&Cancellation>,
) -> Option<F::Output> {
    tokio::pin!(future);
    let Some(cancel) = cancel else {
        return Some(future.await);
    };
    if cancel.is_cancelled() {
        return None;
    }
    let mut poll = tokio::time::interval(Duration::from_millis(10));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            output = &mut future => return Some(output),
            _ = poll.tick() => {
                if cancel.is_cancelled() {
                    return None;
                }
            }
        }
    }
}

fn search_options_to_protocol(options: SearchOptions) -> SearchOptionsParams {
    SearchOptionsParams {
        case_sensitive: options.case_sensitive,
        regex: options.regex,
        whole_word: options.whole_word,
        smart_case: options.smart_case,
        hidden: options.hidden,
        limit: options.limit,
        timeout_ms: options.timeout_ms,
        max_files: options.max_files,
        exclude: options.exclude,
        include: options.include,
        preserve_case: options.preserve_case,
        context_lines: options.context_lines,
        multiline: options.multiline,
        use_gitignore: options.use_gitignore,
    }
}

fn name_search_result_from_protocol(result: FilesFindResult) -> NameSearchResult {
    NameSearchResult {
        hits: result
            .hits
            .into_iter()
            .map(|hit: FileFindHit| FindHit {
                path: hit.path,
                name: hit.name,
                kind: entry_kind_from_protocol(hit.kind),
                score: hit.score,
            })
            .collect(),
        truncated: result.truncated,
        timed_out: result.timed_out,
    }
}

fn remote_content_result_from_protocol(result: FilesSearchResult) -> RemoteContentResult {
    let hits: Vec<RemoteContentHit> = result
        .hits
        .into_iter()
        .map(|hit: FileSearchHit| RemoteContentHit {
            path: hit.path,
            line: hit.line,
            preview: hit.preview,
            context_before: hit.context_before,
            context_after: hit.context_after,
        })
        .collect();
    RemoteContentResult {
        files: group_remote_hits(&hits),
        truncated: result.truncated,
        timed_out: result.timed_out,
    }
}

/// Search invalid-parameter errors carry the query error text (for example
/// `invalid regex: ...`); keep it intact instead of rewriting it into a bad
/// path.
fn map_search_client_error(error: ClientError, query: &str) -> FsError {
    match error {
        ClientError::Protocol(error) if error.code == ErrorCode::InvalidParams => {
            FsError::Io(error.message)
        }
        other => map_client_error(other, query),
    }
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
    use std::collections::HashMap;
    use std::sync::Mutex;

    use cob_server_protocol::{
        ClientMessage, GitBranchEntry, GitCommitEntry, GitFileEntry, PROTOCOL_VERSION,
        PlatformInfo, ServerMessage, decode, encode, encode_file_bytes,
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

    async fn handle_request(
        method: &str,
        params: Value,
        requests: &RequestLog,
        failures: &HashMap<String, ProtocolError>,
    ) -> Result<Value, ProtocolError> {
        requests
            .lock()
            .unwrap()
            .push((method.to_string(), params.clone()));
        if let Some(error) = failures.get(method) {
            return Err(error.clone());
        }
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
            METHOD_FILES_FIND => {
                let params: FilesFindParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                match params.query.as_str() {
                    "slow" | "cancel" => {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        to_value(FilesFindResult {
                            workspace_id: params.workspace_id,
                            hits: vec![FileFindHit {
                                path: "src/slow.rs".into(),
                                name: "slow.rs".into(),
                                kind: FileKind::File,
                                score: 100,
                            }],
                            truncated: false,
                            timed_out: false,
                        })
                    }
                    "bad" => Err(ProtocolError::new(
                        ErrorCode::InvalidParams,
                        "invalid regex: unclosed group",
                    )),
                    "missing" => Err(ProtocolError::new(
                        ErrorCode::NotFound,
                        "not found: missing",
                    )),
                    "malformed" => Ok(serde_json::json!({
                        "workspace_id": params.workspace_id
                    })),
                    _ => to_value(FilesFindResult {
                        workspace_id: params.workspace_id,
                        hits: vec![
                            FileFindHit {
                                path: "src/main.rs".into(),
                                name: "main.rs".into(),
                                kind: FileKind::File,
                                score: 1200,
                            },
                            FileFindHit {
                                path: "src/assets".into(),
                                name: "assets".into(),
                                kind: FileKind::Dir,
                                score: 3000,
                            },
                        ],
                        truncated: true,
                        timed_out: true,
                    }),
                }
            }
            METHOD_FILES_SEARCH => {
                let params: FilesSearchParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                match params.query.as_str() {
                    "slow" | "cancel" => {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        to_value(FilesSearchResult {
                            workspace_id: params.workspace_id,
                            hits: vec![FileSearchHit {
                                path: "src/slow.rs".into(),
                                line: 1,
                                column: 1,
                                preview: "slow".into(),
                                match_start: 0,
                                match_len: 4,
                                start: 0,
                                end: 4,
                                context_before: Vec::new(),
                                context_after: Vec::new(),
                            }],
                            truncated: false,
                            timed_out: false,
                            files_scanned: 1,
                            files_skipped: 0,
                            elapsed_ms: 200,
                        })
                    }
                    "bad" => Err(ProtocolError::new(
                        ErrorCode::InvalidParams,
                        "invalid regex: unclosed group",
                    )),
                    "missing" => Err(ProtocolError::new(
                        ErrorCode::NotFound,
                        "not found: missing",
                    )),
                    "malformed" => Ok(serde_json::json!({
                        "workspace_id": params.workspace_id
                    })),
                    _ => to_value(FilesSearchResult {
                        workspace_id: params.workspace_id,
                        hits: vec![
                            FileSearchHit {
                                path: "src/a.rs".into(),
                                line: 1,
                                column: 3,
                                preview: "alpha needle".into(),
                                match_start: 6,
                                match_len: 6,
                                start: 6,
                                end: 12,
                                context_before: vec!["before".into()],
                                context_after: vec!["after".into()],
                            },
                            FileSearchHit {
                                path: "src/b.rs".into(),
                                line: 2,
                                column: 1,
                                preview: "needle".into(),
                                match_start: 0,
                                match_len: 6,
                                start: 8,
                                end: 14,
                                context_before: Vec::new(),
                                context_after: Vec::new(),
                            },
                            FileSearchHit {
                                path: "src/a.rs".into(),
                                line: 7,
                                column: 2,
                                preview: "second needle".into(),
                                match_start: 7,
                                match_len: 6,
                                start: 70,
                                end: 76,
                                context_before: Vec::new(),
                                context_after: Vec::new(),
                            },
                        ],
                        truncated: true,
                        timed_out: true,
                        files_scanned: 4,
                        files_skipped: 1,
                        elapsed_ms: 12,
                    }),
                }
            }
            METHOD_GIT_STATUS => {
                let params: GitStatusParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                to_value(GitStatusResult {
                    workspace_id: params.workspace_id,
                    generation: 9,
                    is_repo: true,
                    root: WORKSPACE_ROOT.into(),
                    branch: "main".into(),
                    upstream: Some("origin/main".into()),
                    ahead: 2,
                    behind: 1,
                    operation: "merge".into(),
                    files: vec![GitFileEntry {
                        path: "src/lib.rs".into(),
                        orig_path: Some("src/old.rs".into()),
                        index: 'M',
                        worktree: 'M',
                        staged: true,
                        unstaged: true,
                        kind: "modified".into(),
                        label: "MM".into(),
                    }],
                    ignored: vec!["target/".into()],
                    error: None,
                })
            }
            METHOD_GIT_DIFF => {
                let params: GitDiffParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                to_value(GitDiffResult {
                    workspace_id: params.workspace_id,
                    generation: 9,
                    path: params.path,
                    staged: params.staged,
                    text: "@@ -1 +1 @@\n-old\n+new\n".into(),
                    binary: true,
                    truncated: true,
                })
            }
            METHOD_GIT_LOG => {
                let params: GitLogParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                to_value(GitLogResult {
                    workspace_id: params.workspace_id,
                    generation: 9,
                    commits: vec![GitCommitEntry {
                        hash: "abc1234".into(),
                        author: "Ada".into(),
                        date: "2026-12-19".into(),
                        subject: "initial".into(),
                    }],
                })
            }
            METHOD_GIT_SHOW => {
                let params: GitShowParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                to_value(GitShowResult {
                    workspace_id: params.workspace_id,
                    generation: 9,
                    hash: "abc1234".into(),
                    author: "Ada".into(),
                    date: "2026-12-19".into(),
                    message: "initial\n\nbody\n".into(),
                    patch: "diff --git a/a.txt b/a.txt\n".into(),
                    truncated: true,
                })
            }
            METHOD_GIT_BRANCHES => {
                let params: GitBranchesParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                to_value(GitBranchesResult {
                    workspace_id: params.workspace_id,
                    generation: 9,
                    branches: vec![
                        GitBranchEntry {
                            name: "main".into(),
                            current: true,
                            upstream: Some("origin/main".into()),
                            ahead: 2,
                            behind: 1,
                        },
                        GitBranchEntry {
                            name: "topic".into(),
                            current: false,
                            upstream: None,
                            ahead: 0,
                            behind: 0,
                        },
                    ],
                })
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

    async fn scripted_server(
        stream: DuplexStream,
        requests: RequestLog,
        failures: Arc<HashMap<String, ProtocolError>>,
    ) {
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
                capabilities: vec![
                    "files".into(),
                    "workspace".into(),
                    "search".into(),
                    "git".into(),
                ],
                heartbeat_interval_ms: 15_000,
            },
        )
        .await;
        while let Some(frame) = read_wire(&mut reader).await {
            match decode::<ClientMessage>(&frame).unwrap() {
                ClientMessage::Request { id, method, params } => {
                    let reply = match handle_request(&method, params, &requests, &failures).await {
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

    async fn open_fs_with_failures(
        failures: HashMap<String, ProtocolError>,
    ) -> (ServerFs, RequestLog, JoinHandle<()>) {
        let (client_side, server_side) = duplex(256 * 1024);
        let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
        let server = tokio::spawn(scripted_server(
            server_side,
            requests.clone(),
            Arc::new(failures),
        ));
        let (client, welcome) = Client::connect(client_side, ClientIdentity::default())
            .await
            .unwrap();
        assert_eq!(welcome.protocol_version, PROTOCOL_VERSION);
        let fs = ServerFs::open(Arc::new(client), WORKSPACE_ROOT)
            .await
            .unwrap();
        (fs, requests, server)
    }

    async fn open_test_fs() -> (ServerFs, RequestLog, JoinHandle<()>) {
        open_fs_with_failures(HashMap::new()).await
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
        let _server = tokio::spawn(scripted_server(
            server_side,
            requests,
            Arc::new(HashMap::new()),
        ));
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

    fn sample_search_options() -> SearchOptions {
        SearchOptions {
            case_sensitive: true,
            regex: true,
            whole_word: true,
            smart_case: true,
            hidden: true,
            limit: 7,
            timeout_ms: 1234,
            max_files: 55,
            exclude: vec!["dist/**".into()],
            include: vec!["*.rs".into()],
            preserve_case: true,
            context_lines: 3,
            multiline: true,
            use_gitignore: false,
        }
    }

    fn expected_search_options() -> SearchOptionsParams {
        SearchOptionsParams {
            case_sensitive: true,
            regex: true,
            whole_word: true,
            smart_case: true,
            hidden: true,
            limit: 7,
            timeout_ms: 1234,
            max_files: 55,
            exclude: vec!["dist/**".into()],
            include: vec!["*.rs".into()],
            preserve_case: true,
            context_lines: 3,
            multiline: true,
            use_gitignore: false,
        }
    }

    #[tokio::test]
    async fn find_names_round_trips_options_and_hits() {
        let (fs, requests, _server) = open_test_fs().await;
        let result = fs
            .find_names(
                "main",
                sample_search_options(),
                Duration::from_secs(5),
                None,
            )
            .resolve()
            .await
            .unwrap();
        assert_eq!(result.hits.len(), 2);
        assert_eq!(result.hits[0].path, "src/main.rs");
        assert_eq!(result.hits[0].name, "main.rs");
        assert_eq!(result.hits[0].kind, EntryKind::File);
        assert_eq!(result.hits[0].score, 1200);
        assert_eq!(result.hits[1].path, "src/assets");
        assert_eq!(result.hits[1].name, "assets");
        assert_eq!(result.hits[1].kind, EntryKind::Dir);
        assert_eq!(result.hits[1].score, 3000);
        assert!(result.truncated);
        assert!(result.timed_out);

        let params: FilesFindParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_FIND)).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        assert_eq!(params.query, "main");
        assert_eq!(params.options, expected_search_options());
    }

    #[tokio::test]
    async fn search_content_groups_hits_and_preserves_flags() {
        let (fs, requests, _server) = open_test_fs().await;
        let result = fs
            .search_content(
                "needle",
                sample_search_options(),
                Duration::from_secs(5),
                None,
            )
            .resolve()
            .await
            .unwrap();
        assert_eq!(result.files.len(), 2);
        assert_eq!(result.files[0].path, "src/a.rs");
        assert_eq!(result.files[0].name(), "a.rs");
        assert_eq!(result.files[0].folder(), "src");
        assert_eq!(result.files[0].hits.len(), 2);
        assert_eq!(result.files[0].hits[0].line, 1);
        assert_eq!(result.files[0].hits[0].preview, "alpha needle");
        assert_eq!(result.files[0].hits[1].line, 7);
        assert_eq!(result.files[0].hits[1].preview, "second needle");
        assert_eq!(result.files[1].path, "src/b.rs");
        assert_eq!(result.files[1].hits.len(), 1);
        assert_eq!(result.files[1].hits[0].line, 2);
        assert_eq!(result.files[1].hits[0].preview, "needle");
        assert!(result.truncated);
        assert!(result.timed_out);

        let params: FilesSearchParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_SEARCH)).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        assert_eq!(params.query, "needle");
        assert_eq!(params.options, expected_search_options());
    }

    #[tokio::test]
    async fn search_protocol_errors_map_to_fs_errors() {
        let (fs, requests, _server) = open_test_fs().await;

        let bad_find = fs
            .find_names(
                "bad",
                SearchOptions::default(),
                Duration::from_secs(5),
                None,
            )
            .resolve()
            .await
            .err()
            .expect("find error");
        assert!(
            matches!(bad_find, FsError::Io(message) if message == "invalid regex: unclosed group")
        );
        let bad_search = fs
            .search_content(
                "bad",
                SearchOptions::default(),
                Duration::from_secs(5),
                None,
            )
            .resolve()
            .await
            .err()
            .expect("search error");
        assert!(
            matches!(bad_search, FsError::Io(message) if message == "invalid regex: unclosed group")
        );

        let missing_find = fs
            .find_names(
                "missing",
                SearchOptions::default(),
                Duration::from_secs(5),
                None,
            )
            .resolve()
            .await
            .err()
            .expect("find error");
        assert!(matches!(missing_find, FsError::NotFound(path) if path == "missing"));
        let missing_search = fs
            .search_content(
                "missing",
                SearchOptions::default(),
                Duration::from_secs(5),
                None,
            )
            .resolve()
            .await
            .err()
            .expect("search error");
        assert!(matches!(missing_search, FsError::NotFound(path) if path == "missing"));

        let malformed_find = fs
            .find_names(
                "malformed",
                SearchOptions::default(),
                Duration::from_secs(5),
                None,
            )
            .resolve()
            .await
            .err()
            .expect("find error");
        assert!(
            matches!(malformed_find, FsError::Io(message) if message.contains("invalid files.find result"))
        );
        let malformed_search = fs
            .search_content(
                "malformed",
                SearchOptions::default(),
                Duration::from_secs(5),
                None,
            )
            .resolve()
            .await
            .err()
            .expect("search error");
        assert!(
            matches!(malformed_search, FsError::Io(message) if message.contains("invalid files.search result"))
        );

        let methods: Vec<String> = requests
            .lock()
            .unwrap()
            .iter()
            .map(|(method, _)| method.clone())
            .collect();
        assert!(methods.iter().any(|method| method == METHOD_FILES_FIND));
        assert!(methods.iter().any(|method| method == METHOD_FILES_SEARCH));
    }

    #[tokio::test]
    async fn search_timeout_and_cancellation_return_empty_results() {
        let (fs, requests, _server) = open_test_fs().await;

        let cancelled = Cancellation::new();
        cancelled.cancel();
        let pre_cancelled = fs
            .find_names(
                "main",
                SearchOptions::default(),
                Duration::from_secs(5),
                Some(cancelled),
            )
            .resolve()
            .await
            .unwrap();
        assert!(pre_cancelled.hits.is_empty());
        assert!(!pre_cancelled.truncated);
        assert!(!pre_cancelled.timed_out);
        assert!(
            requests
                .lock()
                .unwrap()
                .iter()
                .all(|(method, _)| method != METHOD_FILES_FIND)
        );

        let timed_out = fs
            .search_content(
                "slow",
                SearchOptions::default(),
                Duration::from_millis(20),
                None,
            )
            .resolve()
            .await
            .unwrap();
        assert!(timed_out.files.is_empty());
        assert!(timed_out.timed_out);
        assert!(!timed_out.truncated);

        let token = Cancellation::new();
        let canceller = token.clone();
        let trigger = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            canceller.cancel();
        });
        let cancelled_find = fs
            .find_names(
                "cancel",
                SearchOptions::default(),
                Duration::from_secs(5),
                Some(token),
            )
            .resolve()
            .await
            .unwrap();
        trigger.await.unwrap();
        assert!(cancelled_find.hits.is_empty());
        assert!(!cancelled_find.truncated);
        assert!(!cancelled_find.timed_out);
    }

    #[tokio::test]
    async fn git_read_only_queries_round_trip() {
        let (fs, requests, _server) = open_test_fs().await;

        let status = fs.git_status().resolve().await.unwrap();
        assert_eq!(status.workspace_id, WORKSPACE_ID);
        assert_eq!(status.generation, 9);
        assert!(status.is_repo);
        assert_eq!(status.root, WORKSPACE_ROOT);
        assert_eq!(status.branch, "main");
        assert_eq!(status.upstream.as_deref(), Some("origin/main"));
        assert_eq!(status.ahead, 2);
        assert_eq!(status.behind, 1);
        assert_eq!(status.operation, "merge");
        assert_eq!(status.files.len(), 1);
        assert_eq!(status.files[0].path, "src/lib.rs");
        assert_eq!(status.files[0].orig_path.as_deref(), Some("src/old.rs"));
        assert_eq!(status.files[0].index, 'M');
        assert_eq!(status.files[0].worktree, 'M');
        assert!(status.files[0].staged);
        assert!(status.files[0].unstaged);
        assert_eq!(status.files[0].kind, "modified");
        assert_eq!(status.files[0].label, "MM");
        assert_eq!(status.ignored, vec!["target/".to_string()]);
        assert_eq!(status.error, None);
        let params: GitStatusParams =
            serde_json::from_value(last_params(&requests, METHOD_GIT_STATUS)).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);

        let diff = fs
            .git_diff("src/lib.rs", Some("src/old.rs"), true)
            .resolve()
            .await
            .unwrap();
        assert_eq!(diff.workspace_id, WORKSPACE_ID);
        assert_eq!(diff.generation, 9);
        assert_eq!(diff.path, "src/lib.rs");
        assert!(diff.staged);
        assert_eq!(diff.text, "@@ -1 +1 @@\n-old\n+new\n");
        assert!(diff.binary);
        assert!(diff.truncated);
        let params: GitDiffParams =
            serde_json::from_value(last_params(&requests, METHOD_GIT_DIFF)).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        assert_eq!(params.path, "src/lib.rs");
        assert_eq!(params.orig_path.as_deref(), Some("src/old.rs"));
        assert!(params.staged);

        let log = fs.git_log(7).resolve().await.unwrap();
        assert_eq!(log.workspace_id, WORKSPACE_ID);
        assert_eq!(log.generation, 9);
        assert_eq!(log.commits.len(), 1);
        assert_eq!(log.commits[0].hash, "abc1234");
        assert_eq!(log.commits[0].author, "Ada");
        assert_eq!(log.commits[0].date, "2026-12-19");
        assert_eq!(log.commits[0].subject, "initial");
        let params: GitLogParams =
            serde_json::from_value(last_params(&requests, METHOD_GIT_LOG)).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        assert_eq!(params.limit, 7);

        let show = fs.git_show("HEAD~1").resolve().await.unwrap();
        assert_eq!(show.workspace_id, WORKSPACE_ID);
        assert_eq!(show.generation, 9);
        assert_eq!(show.hash, "abc1234");
        assert_eq!(show.author, "Ada");
        assert_eq!(show.date, "2026-12-19");
        assert_eq!(show.message, "initial\n\nbody\n");
        assert_eq!(show.patch, "diff --git a/a.txt b/a.txt\n");
        assert!(show.truncated);
        let params: GitShowParams =
            serde_json::from_value(last_params(&requests, METHOD_GIT_SHOW)).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        assert_eq!(params.revision, "HEAD~1");

        let branches = fs.git_branches().resolve().await.unwrap();
        assert_eq!(branches.workspace_id, WORKSPACE_ID);
        assert_eq!(branches.generation, 9);
        assert_eq!(branches.branches.len(), 2);
        assert_eq!(branches.branches[0].name, "main");
        assert!(branches.branches[0].current);
        assert_eq!(
            branches.branches[0].upstream.as_deref(),
            Some("origin/main")
        );
        assert_eq!(branches.branches[0].ahead, 2);
        assert_eq!(branches.branches[0].behind, 1);
        assert_eq!(branches.branches[1].name, "topic");
        assert!(!branches.branches[1].current);
        assert_eq!(branches.branches[1].upstream, None);
        let params: GitBranchesParams =
            serde_json::from_value(last_params(&requests, METHOD_GIT_BRANCHES)).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
    }

    #[tokio::test]
    async fn git_read_only_errors_map_to_fs_errors() {
        let failures = HashMap::from([
            (
                METHOD_GIT_STATUS.to_string(),
                ProtocolError::new(ErrorCode::NotARepository, "not a git repository"),
            ),
            (
                METHOD_GIT_DIFF.to_string(),
                ProtocolError::new(ErrorCode::NotFound, "not found: src/lib.rs"),
            ),
            (
                METHOD_GIT_LOG.to_string(),
                ProtocolError::new(ErrorCode::InvalidParams, "log limit must be at least 1"),
            ),
            (
                METHOD_GIT_SHOW.to_string(),
                ProtocolError::new(ErrorCode::PermissionDenied, "permission denied"),
            ),
            (
                METHOD_GIT_BRANCHES.to_string(),
                ProtocolError::new(ErrorCode::Internal, "boom"),
            ),
        ]);
        let (fs, _requests, _server) = open_fs_with_failures(failures).await;

        let status = fs.git_status().resolve().await.unwrap_err();
        assert!(matches!(status, FsError::Io(message) if message == "not a git repository"));
        let diff = fs
            .git_diff("src/lib.rs", None, false)
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(diff, FsError::NotFound(path) if path == "src/lib.rs"));
        let log = fs.git_log(0).resolve().await.unwrap_err();
        assert!(matches!(log, FsError::BadPath(path) if path == WORKSPACE_ROOT));
        let show = fs.git_show("abc1234").resolve().await.unwrap_err();
        assert!(matches!(show, FsError::Io(message) if message == "permission denied"));
        let branches = fs.git_branches().resolve().await.unwrap_err();
        assert!(matches!(branches, FsError::Io(message) if message == "boom"));
    }
}
