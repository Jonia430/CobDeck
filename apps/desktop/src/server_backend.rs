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

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cob_fs::{
    Cancellation, DeleteOutcome, Entry, EntryKind, FileBytes as FsFileBytes,
    FileContent as FsFileContent, FindHit, FsError, LineEnding as FsLineEnding, Listing,
    TextEncoding as FsTextEncoding, WriteResult,
};
use cob_git::CommitOptions;
use cob_search::SearchOptions;
use cob_server_bootstrap::{BootstrapError, ServerInstall, open_stdio_stream_with_ttl};
use cob_server_client::{Client, ClientError, ClientIdentity, EventView};
use cob_server_protocol::{
    CreateFileParams, CreateKind, DeleteFileParams, DeleteFileResult, DownloadBeginParams,
    DownloadBeginResult, ErrorCode, EventsSinceParams, EventsSinceResult,
    FileBytes as ProtocolFileBytes, FileContent as ProtocolFileContent,
    FileEntry as ProtocolFileEntry, FileFindHit, FileKind, FileListing, FilePathParams,
    FileWriteResult, FilesFindParams, FilesFindResult, FilesSearchParams, FilesSearchResult,
    GitBranchDeleteParams, GitBranchParams, GitBranchesParams, GitBranchesResult, GitCommitParams,
    GitCommitResult, GitDiffParams, GitDiffResult, GitDiscardParams, GitLogParams, GitLogResult,
    GitPathsParams, GitPushParams, GitShowParams, GitShowResult, GitStatusParams, GitStatusResult,
    LineEnding as ProtocolLineEnding, ListFilesParams, METHOD_EVENTS_SINCE, METHOD_FILES_COPY,
    METHOD_FILES_CREATE, METHOD_FILES_DELETE, METHOD_FILES_FIND, METHOD_FILES_LIST,
    METHOD_FILES_READ, METHOD_FILES_READ_BYTES, METHOD_FILES_RENAME, METHOD_FILES_RESTORE_TRASH,
    METHOD_FILES_SEARCH, METHOD_FILES_STAT, METHOD_FILES_WRITE, METHOD_GIT_BRANCH_CREATE,
    METHOD_GIT_BRANCH_DELETE, METHOD_GIT_BRANCH_SWITCH, METHOD_GIT_BRANCHES, METHOD_GIT_COMMIT,
    METHOD_GIT_DIFF, METHOD_GIT_DISCARD, METHOD_GIT_LOG, METHOD_GIT_PUSH, METHOD_GIT_SHOW,
    METHOD_GIT_STAGE, METHOD_GIT_STATUS, METHOD_GIT_UNSTAGE, METHOD_WORKSPACE_OPEN,
    OpenWorkspaceParams, OperationResult, ProtocolError, RestoreTrashParams, SearchOptionsParams,
    TextEncoding as ProtocolTextEncoding, TransferFileParams, UnsubscribeEventsResult,
    UploadBeginParams, WorkspaceInfo, WriteFileParams, decode_file_bytes,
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
                ClientError::Protocol(ref detail) if detail.code == ErrorCode::UnsupportedProtocol => {
                    FsError::Io(format!("{} ({error})", crate::i18n::tr("Server 协议不兼容，请在保存会话后更新并重启远程服务")))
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
    /// `false` just like the local backend.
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

    /// Delete one entry. `trash` asks the server to move it to the host's
    /// system trash; the outcome mirrors the server's `recycled` flag. A reply
    /// with `ok = false` is an error.
    pub(crate) fn delete(
        &self,
        path: &str,
        recursive: bool,
        trash: bool,
    ) -> FsReply<DeleteOutcome> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let params = DeleteFileParams {
                workspace_id: backend.workspace.id.clone(),
                path: path.clone(),
                recursive,
                trash,
                idempotency_key: None,
            };
            let result: DeleteFileResult =
                backend.request(METHOD_FILES_DELETE, &params, &path).await?;
            if !result.ok {
                return Err(FsError::Io("server did not complete delete".to_string()));
            }
            Ok(if result.recycled {
                DeleteOutcome::Recycled
            } else {
                DeleteOutcome::Permanent
            })
        })
    }

    /// Restore the most recently trashed copy of `path` through
    /// `files.restore_trash`.
    pub(crate) fn restore_trash(&self, path: &str) -> FsReply<()> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let params = RestoreTrashParams {
                workspace_id: backend.workspace.id.clone(),
                path: path.clone(),
            };
            let result: OperationResult = backend
                .request(METHOD_FILES_RESTORE_TRASH, &params, &path)
                .await?;
            ensure_operation(result, "restore trash")
        })
    }

    /// File-name search through the server's `files.find` RPC.
    ///
    /// Covers the same outcome flags as the local backend: a cancelled
    /// search returns an empty result, a client-side RPC timeout returns an
    /// empty result with `timed_out` set, and a server-returned `timed_out` /
    /// `truncated` flag is preserved.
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
            let mut options = search_options_to_protocol(options);
            // Match the local backend: the desktop deadline is also the
            // server-side search budget in `options.timeout_ms`.
            options.timeout_ms = timeout_millis(timeout);
            let params = FilesFindParams {
                workspace_id: backend.workspace.id.clone(),
                query: query.clone(),
                options,
            };
            let request = search_request::<_, FilesFindResult>(
                &backend.client,
                METHOD_FILES_FIND,
                &params,
                timeout,
                cancel.as_ref(),
            );
            match request.await {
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
    /// Preserve first-seen file order and exact occurrence ranges.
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
            let mut options = search_options_to_protocol(options);
            // Match the local backend: the desktop deadline is also the
            // server-side search budget in `options.timeout_ms`.
            options.timeout_ms = timeout_millis(timeout);
            let params = FilesSearchParams {
                workspace_id: backend.workspace.id.clone(),
                query: query.clone(),
                options,
            };
            let request = search_request::<_, FilesSearchResult>(
                &backend.client,
                METHOD_FILES_SEARCH,
                &params,
                timeout,
                cancel.as_ref(),
            );
            match request.await {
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
    pub(crate) fn git_log(&self, limit: u32, offset: u32) -> FsReply<GitLogResult> {
        let backend = self.clone();
        pending(async move {
            backend
                .request(
                    METHOD_GIT_LOG,
                    &GitLogParams {
                        offset,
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
            if backend.client.is_local() {
                return backend
                    .request(
                        METHOD_GIT_SHOW,
                        &serde_json::json!({
                            "workspace_id": backend.workspace.id,
                            "revision": revision,
                            "allow_large": true,
                        }),
                        &revision,
                    )
                    .await;
            }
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

    pub(crate) fn git_repository(&self) -> FsReply<cob_server_protocol::GitRepository> {
        let backend = self.clone();
        pending(async move {
            let params = GitBranchesParams { workspace_id: backend.workspace.id.clone() };
            backend.request(cob_server_protocol::METHOD_GIT_REPOSITORY, &params, backend.root()).await
        })
    }

    pub(crate) fn git_stash_show(&self, revision: String) -> FsReply<GitShowResult> {
        let backend = self.clone();
        pending(async move {
            let params = GitShowParams { workspace_id: backend.workspace.id.clone(), revision };
            backend.request(cob_server_protocol::METHOD_GIT_STASH_SHOW, &params, backend.root()).await
        })
    }

    pub(crate) fn git_action(&self, action: cob_server_protocol::GitAction) -> FsReply<()> {
        let backend = self.clone();
        pending(async move {
            let params = cob_server_protocol::GitActionParams {
                workspace_id: backend.workspace.id.clone(), action, idempotency_key: None,
            };
            let result = backend.request(cob_server_protocol::METHOD_GIT_ACTION, &params, backend.root()).await?;
            ensure_operation(result, "git action")
        })
    }

    pub(crate) fn git_integrate(&self, method: &'static str, mut params: cob_server_protocol::GitIntegrationParams) -> FsReply<()> {
        let backend = self.clone();
        params.workspace_id.clone_from(&backend.workspace.id);
        pending(async move {
            let result = backend.request(method, &params, backend.root()).await?;
            ensure_operation(result, method)
        })
    }

    /// `git.stage` for `paths`, or every change when `all` is set.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_stage(&self, paths: Vec<String>, all: bool) -> FsReply<()> {
        let backend = self.clone();
        pending(async move {
            let params = GitPathsParams {
                workspace_id: backend.workspace.id.clone(),
                paths,
                all,
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(METHOD_GIT_STAGE, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, "stage")
        })
    }

    /// `git.unstage` for `paths`, or every staged change when `all` is set.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_unstage(&self, paths: Vec<String>, all: bool) -> FsReply<()> {
        let backend = self.clone();
        pending(async move {
            let params = GitPathsParams {
                workspace_id: backend.workspace.id.clone(),
                paths,
                all,
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(METHOD_GIT_UNSTAGE, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, "unstage")
        })
    }

    /// `git.discard` for `paths`; `staged` also resets the index copy.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_discard(&self, paths: Vec<String>, staged: bool) -> FsReply<()> {
        let backend = self.clone();
        pending(async move {
            let params = GitDiscardParams {
                workspace_id: backend.workspace.id.clone(),
                paths,
                staged,
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(METHOD_GIT_DISCARD, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, "discard")
        })
    }

    /// `git.commit` with `message` and the shared commit flags.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_commit(
        &self,
        message: &str,
        options: CommitOptions,
    ) -> FsReply<GitCommitResult> {
        let backend = self.clone();
        let message = message.to_string();
        pending(async move {
            let params = GitCommitParams {
                workspace_id: backend.workspace.id.clone(),
                message,
                amend: options.amend,
                all: options.all,
                sign_off: options.sign_off,
                no_verify: options.no_verify,
                allow_empty: options.allow_empty,
                idempotency_key: None,
            };
            backend
                .request(METHOD_GIT_COMMIT, &params, &backend.workspace.root)
                .await
        })
    }

    /// `git.push` for the bound workspace.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_push(&self) -> FsReply<()> {
        let backend = self.clone();
        pending(async move {
            let params = GitPushParams {
                workspace_id: backend.workspace.id.clone(),
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(METHOD_GIT_PUSH, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, "push")
        })
    }

    /// `git.branch.create` for `name` (creates and checks out the branch).
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_branch_create(&self, name: &str) -> FsReply<()> {
        self.git_create(name, METHOD_GIT_BRANCH_CREATE)
    }

    pub(crate) fn git_worktree_create(&self, name: &str) -> FsReply<()> {
        self.git_create(name, cob_server_protocol::METHOD_GIT_WORKTREE_CREATE)
    }

    fn git_create(&self, name: &str, method: &'static str) -> FsReply<()> {
        let backend = self.clone();
        let name = name.to_string();
        pending(async move {
            let params = GitBranchParams {
                workspace_id: backend.workspace.id.clone(),
                name,
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(method, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, method)
        })
    }

    /// `git.branch.switch` to `name`.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_branch_switch(&self, name: &str) -> FsReply<()> {
        let backend = self.clone();
        let name = name.to_string();
        pending(async move {
            let params = GitBranchParams {
                workspace_id: backend.workspace.id.clone(),
                name,
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(METHOD_GIT_BRANCH_SWITCH, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, "branch switch")
        })
    }

    /// `git.branch.delete` for `name`; `force` allows deleting unmerged branches.
    ///
    /// Sends no idempotency key (`idempotency_key: None`, omitted on the wire).
    pub(crate) fn git_branch_delete(&self, name: &str, force: bool) -> FsReply<()> {
        let backend = self.clone();
        let name = name.to_string();
        pending(async move {
            let params = GitBranchDeleteParams {
                workspace_id: backend.workspace.id.clone(),
                name,
                force,
                idempotency_key: None,
            };
            let result: OperationResult = backend
                .request(METHOD_GIT_BRANCH_DELETE, &params, &backend.workspace.root)
                .await?;
            ensure_operation(result, "branch delete")
        })
    }

    /// Subscribe this connection to workspace events and return a handle.
    ///
    /// The receiver is registered before `events.subscribe` is sent so an
    /// event pushed right after the subscribe reply is never missed. An empty
    /// `topics` list subscribes to every topic; repeating a subscription
    /// merges topics on the server.
    pub(crate) fn subscribe_events(&self, topics: Vec<String>) -> FsReply<EventSubscription> {
        let backend = self.clone();
        pending(async move {
            let client = backend.client.workspace_channel()
                .ok_or_else(|| map_client_error(ClientError::Closed, &backend.workspace.root))?;
            let wanted = topics.clone();
            let events = client
                .events_matching(move |event| wanted.is_empty() || wanted.contains(&event.topic))
                .await;
            let subscribed = client
                .subscribe_events_topics(&backend.workspace.id, topics.clone())
                .await
                .map_err(|error| map_client_error(error, &backend.workspace.root))?;
            Ok(EventSubscription {
                client,
                workspace_id: backend.workspace.id.clone(),
                root: backend.workspace.root.clone(),
                topics,
                generation: subscribed.generation,
                last_seq: subscribed.seq,
                events,
            })
        })
    }

    /// Remove topics from this connection's subscription for the bound
    /// workspace. An empty `topics` list removes the whole subscription.
    pub(crate) fn unsubscribe_events(
        &self,
        topics: Vec<String>,
    ) -> FsReply<UnsubscribeEventsResult> {
        let backend = self.clone();
        pending(async move {
            unsubscribe_client_events(
                &backend.client,
                &backend.workspace.id,
                topics,
                &backend.workspace.root,
            )
            .await
        })
    }

    /// Replay retained workspace events after `after_seq`, optionally filtered
    /// to `topics` (empty means every retained topic).
    pub(crate) fn events_since(
        &self,
        after_seq: u64,
        topics: Vec<String>,
    ) -> FsReply<EventsSinceResult> {
        let backend = self.clone();
        pending(async move {
            events_since_request(
                &backend.client,
                &backend.workspace.id,
                after_seq,
                topics,
                &backend.workspace.root,
            )
            .await
        })
    }

    /// Upload raw bytes in chunks with progress and cooperative cancellation.
    ///
    /// Progress receives `(received, total)`. A pre-cancelled transfer returns
    /// [`transfer_cancelled`] without opening a session; a failure or
    /// cancellation after `files.upload.begin` sends `files.upload.cancel`
    /// before returning so the server discards its staged upload.
    pub(crate) fn upload_bytes<P>(
        &self,
        path: &str,
        bytes: &[u8],
        expected_etag: Option<&str>,
        force: bool,
        cancel: Option<Cancellation>,
        progress: P,
    ) -> FsReply<WriteResult>
    where
        P: FnMut(u64, u64) + Send + 'static,
    {
        let backend = self.clone();
        let path = path.to_string();
        let bytes = bytes.to_vec();
        let expected_etag = expected_etag.map(str::to_string);
        pending(async move {
            let mut progress = progress;
            if is_cancelled(&cancel) {
                return Err(transfer_cancelled());
            }
            let total = bytes.len() as u64;
            let begin = backend
                .client
                .upload_begin(&UploadBeginParams {
                    workspace_id: backend.workspace.id.clone(),
                    path: path.clone(),
                    size: Some(total),
                    expected_etag,
                    force,
                    idempotency_key: None,
                })
                .await
                .map_err(|error| map_client_error(error, &path))?;
            if is_cancelled(&cancel) {
                let _ = backend.client.upload_cancel(&begin.upload_id).await;
                return Err(transfer_cancelled());
            }
            let chunk_size = usize::try_from(begin.chunk_size)
                .unwrap_or(usize::MAX)
                .max(1);
            let mut offset = 0usize;
            while offset < bytes.len() {
                if is_cancelled(&cancel) {
                    let _ = backend.client.upload_cancel(&begin.upload_id).await;
                    return Err(transfer_cancelled());
                }
                let end = offset.saturating_add(chunk_size).min(bytes.len());
                let chunk = &bytes[offset..end];
                let uploaded = match wait_for_request(
                    backend
                        .client
                        .upload_chunk(&begin.upload_id, offset as u64, chunk, None),
                    cancel.as_ref(),
                )
                .await
                {
                    None => {
                        let _ = backend.client.upload_cancel(&begin.upload_id).await;
                        return Err(transfer_cancelled());
                    }
                    Some(Ok(progress)) => progress,
                    Some(Err(error)) => {
                        let _ = backend.client.upload_cancel(&begin.upload_id).await;
                        return Err(map_client_error(error, &path));
                    }
                };
                if uploaded.received != end as u64 {
                    let _ = backend.client.upload_cancel(&begin.upload_id).await;
                    return Err(FsError::Io(format!(
                        "server reported {} received bytes after uploading {} bytes",
                        uploaded.received, end
                    )));
                }
                offset = end;
                progress(offset as u64, total);
            }
            if is_cancelled(&cancel) {
                let _ = backend.client.upload_cancel(&begin.upload_id).await;
                return Err(transfer_cancelled());
            }
            match backend.client.upload_finish(&begin.upload_id, None).await {
                Ok(written) => Ok(write_result_from_protocol(written)),
                Err(error) => {
                    let _ = backend.client.upload_cancel(&begin.upload_id).await;
                    Err(map_client_error(error, &path))
                }
            }
        })
    }

    /// Open a resumable download session for `path` and return its pinned
    /// revision metadata. Keep the result to pass to [`Self::resume_download`],
    /// which copies the session's `etag` and `mtime` onto the downloaded file.
    pub(crate) fn begin_download(&self, path: &str) -> FsReply<DownloadBeginResult> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            backend
                .client
                .download_begin(&DownloadBeginParams {
                    workspace_id: backend.workspace.id.clone(),
                    path: path.clone(),
                })
                .await
                .map_err(|error| map_client_error(error, &path))
        })
    }

    /// Continue an open download `session` from the contiguous `partial`
    /// prefix using the client resume loop.
    ///
    /// Progress receives `(transferred, size)`, starting with
    /// `(partial.len(), size)` and then once per received chunk. A
    /// pre-cancelled call returns [`transfer_cancelled`] without sending a
    /// request. Unlike [`Self::download_bytes`], protocol, transfer and
    /// chunk-validation errors keep the server session open so the caller can
    /// retry with the same `session`; cooperative cancellation observed through
    /// `wait_for_request` also keeps the session open and does not send
    /// `files.download.cancel`. Call [`Self::download_cancel`] to release it.
    pub(crate) fn resume_download<P>(
        &self,
        session: &DownloadBeginResult,
        partial: &[u8],
        cancel: Option<Cancellation>,
        progress: P,
    ) -> FsReply<FsFileBytes>
    where
        P: FnMut(u64, u64) + Send + 'static,
    {
        let backend = self.clone();
        let session = session.clone();
        let partial = partial.to_vec();
        pending(async move {
            let mut progress = progress;
            if is_cancelled(&cancel) {
                return Err(transfer_cancelled());
            }
            progress(partial.len() as u64, session.size);
            let path = session.path.clone();
            let resumed = wait_for_request(
                backend.client.resume_download_with_progress(
                    &session.download_id,
                    &partial,
                    |transferred, size| progress(transferred, size),
                ),
                cancel.as_ref(),
            )
            .await;
            match resumed {
                None => Err(transfer_cancelled()),
                Some(Ok(resumed)) => Ok(FsFileBytes {
                    path: resumed.path,
                    bytes: resumed.bytes,
                    etag: session.etag,
                    mtime: session.mtime,
                    size: resumed.size,
                }),
                Some(Err(error)) => Err(map_client_error(error, &path)),
            }
        })
    }

    /// Cancel an open download session created by [`Self::begin_download`].
    /// An unknown or already-closed id succeeds as a no-op on the server.
    pub(crate) fn download_cancel(&self, download_id: &str) -> FsReply<()> {
        let backend = self.clone();
        let download_id = download_id.to_string();
        pending(async move {
            let result = backend
                .client
                .download_cancel(&download_id)
                .await
                .map_err(|error| map_client_error(error, &download_id))?;
            ensure_operation(result, "download cancel")
        })
    }

    /// Download a file in chunks with progress and cooperative cancellation.
    ///
    /// Progress receives `(transferred, size)` where `size` is the pinned
    /// revision size from `files.download.begin`. A pre-cancelled download
    /// returns [`transfer_cancelled`] without opening a session; a failure or
    /// cancellation after the session is opened sends `files.download.cancel`
    /// before returning.
    pub(crate) fn download_bytes<P>(
        &self,
        path: &str,
        cancel: Option<Cancellation>,
        progress: P,
    ) -> FsReply<FsFileBytes>
    where
        P: FnMut(u64, u64) + Send + 'static,
    {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let mut progress = progress;
            if is_cancelled(&cancel) {
                return Err(transfer_cancelled());
            }
            let begin = backend
                .client
                .download_begin(&DownloadBeginParams {
                    workspace_id: backend.workspace.id.clone(),
                    path: path.clone(),
                })
                .await
                .map_err(|error| map_client_error(error, &path))?;
            let chunk_size = u64::from(begin.chunk_size.max(1));
            let mut bytes = Vec::new();
            let mut offset = 0u64;
            loop {
                if is_cancelled(&cancel) {
                    let _ = backend.client.download_cancel(&begin.download_id).await;
                    return Err(transfer_cancelled());
                }
                let length = if offset < begin.size {
                    (begin.size - offset).min(chunk_size)
                } else {
                    chunk_size
                };
                let length = u32::try_from(length).unwrap_or(u32::MAX);
                let chunk = match wait_for_request(
                    backend
                        .client
                        .download_chunk(&begin.download_id, offset, length),
                    cancel.as_ref(),
                )
                .await
                {
                    None => {
                        let _ = backend.client.download_cancel(&begin.download_id).await;
                        return Err(transfer_cancelled());
                    }
                    Some(Ok(chunk)) => chunk,
                    Some(Err(error)) => {
                        let _ = backend.client.download_cancel(&begin.download_id).await;
                        return Err(map_client_error(error, &path));
                    }
                };
                let data = match decode_file_bytes(&chunk.data) {
                    Ok(data) => data,
                    Err(error) => {
                        let _ = backend.client.download_cancel(&begin.download_id).await;
                        return Err(FsError::Io(error.message));
                    }
                };
                if chunk.offset != offset {
                    let _ = backend.client.download_cancel(&begin.download_id).await;
                    return Err(FsError::Io(format!(
                        "server returned chunk at {} while {} was requested",
                        chunk.offset, offset
                    )));
                }
                let received = data.len() as u64;
                if offset.saturating_add(received) > begin.size {
                    let _ = backend.client.download_cancel(&begin.download_id).await;
                    return Err(FsError::Io(format!(
                        "server returned more bytes than the {} byte file",
                        begin.size
                    )));
                }
                bytes.extend_from_slice(&data);
                offset = offset.saturating_add(received);
                if received > 0 {
                    progress(offset, begin.size);
                }
                if chunk.eof || received == 0 {
                    break;
                }
            }
            if is_cancelled(&cancel) {
                let _ = backend.client.download_cancel(&begin.download_id).await;
                return Err(transfer_cancelled());
            }
            match backend.client.download_finish(&begin.download_id).await {
                Ok(result) => {
                    if let Err(error) = ensure_operation(result, "download") {
                        let _ = backend.client.download_cancel(&begin.download_id).await;
                        return Err(error);
                    }
                }
                Err(error) => {
                    let _ = backend.client.download_cancel(&begin.download_id).await;
                    return Err(map_client_error(error, &path));
                }
            }
            Ok(FsFileBytes {
                path: begin.path,
                bytes,
                etag: begin.etag,
                mtime: begin.mtime,
                size: begin.size,
            })
        })
    }
}

/// An active subscription to server-pushed events for one workspace.
///
/// Events arrive on the connection's shared broadcast channel; [`Self::recv`]
/// skips events whose payload names a different workspace. Server-side topic
/// filters apply to the whole connection, so call [`Self::unsubscribe`] when
/// the subscription is no longer needed. Dropping the handle only stops local
/// delivery; it does not send `events.unsubscribe`.
pub(crate) struct EventSubscription {
    client: Arc<Client>,
    workspace_id: String,
    root: String,
    topics: Vec<String>,
    generation: u64,
    last_seq: u64,
    events: tokio::sync::mpsc::UnboundedReceiver<EventView>,
}

impl EventSubscription {
    /// Workspace id this handle was subscribed to.
    pub(crate) fn workspace_id(&self) -> &str {
        &self.workspace_id
    }

    /// Workspace generation reported by `events.subscribe`.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Topics requested in `events.subscribe`; empty means all topics.
    pub(crate) fn topics(&self) -> &[String] {
        &self.topics
    }

    /// Sequence of the subscription position or the newest event received.
    pub(crate) fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// Await the next event for this workspace. Returns `None` once the
    /// client's event channel is closed.
    pub(crate) async fn recv(&mut self) -> Option<EventView> {
        loop {
            let event = self.events.recv().await?;
            if self.accepts(&event) {
                self.last_seq = self.last_seq.max(event.seq);
                return Some(event);
            }
        }
    }

    /// Return the next already-delivered event for this workspace, if any.
    pub(crate) fn try_recv(&mut self) -> Option<EventView> {
        loop {
            let event = self.events.try_recv().ok()?;
            if self.accepts(&event) {
                self.last_seq = self.last_seq.max(event.seq);
                return Some(event);
            }
        }
    }

    /// Remove topics from the connection's subscription for this workspace.
    /// An empty `topics` list removes the whole workspace subscription.
    pub(crate) fn unsubscribe(&self, topics: Vec<String>) -> FsReply<UnsubscribeEventsResult> {
        let client = self.client.clone();
        let workspace_id = self.workspace_id.clone();
        let root = self.root.clone();
        pending(
            async move { unsubscribe_client_events(&client, &workspace_id, topics, &root).await },
        )
    }

    /// Replay retained workspace events after `after_seq`, optionally filtered
    /// to `topics` (empty means every retained topic).
    pub(crate) fn events_since(
        &self,
        after_seq: u64,
        topics: Vec<String>,
    ) -> FsReply<EventsSinceResult> {
        let client = self.client.clone();
        let workspace_id = self.workspace_id.clone();
        let root = self.root.clone();
        pending(async move {
            events_since_request(&client, &workspace_id, after_seq, topics, &root).await
        })
    }

    fn accepts(&self, event: &EventView) -> bool {
        match event
            .payload
            .get("workspace_id")
            .and_then(|value| value.as_str())
        {
            Some(workspace) => workspace == self.workspace_id,
            None => true,
        }
    }
}

async fn unsubscribe_client_events(
    client: &Client,
    workspace_id: &str,
    topics: Vec<String>,
    path: &str,
) -> Result<UnsubscribeEventsResult, FsError> {
    client
        .unsubscribe_events_topics(workspace_id, topics)
        .await
        .map_err(|error| map_client_error(error, path))
}

async fn events_since_request(
    client: &Client,
    workspace_id: &str,
    after_seq: u64,
    topics: Vec<String>,
    path: &str,
) -> Result<EventsSinceResult, FsError> {
    let params = EventsSinceParams {
        workspace_id: workspace_id.to_string(),
        after_seq,
        topics,
    };
    client
        .request_typed(METHOD_EVENTS_SINCE, &params)
        .await
        .map_err(|error| map_client_error(error, path))
}

fn is_cancelled(cancel: &Option<Cancellation>) -> bool {
    cancel.as_ref().is_some_and(|token| token.is_cancelled())
}

fn transfer_cancelled() -> FsError {
    FsError::Io("transfer cancelled".to_string())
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

/// Allow time for the final response over SSH after the host hits its scan
/// budget. The host can then return useful partial results with timed_out.
async fn search_request<P: Serialize, R: DeserializeOwned>(
    client: &Client,
    method: &str,
    params: &P,
    timeout: Duration,
    cancel: Option<&Cancellation>,
) -> Option<Result<R, ClientError>> {
    let params = match serde_json::to_value(params) {
        Ok(params) => params,
        Err(error) => {
            return Some(Err(ClientError::Malformed(format!(
                "invalid {method} params: {error}"
            ))));
        }
    };
    let deadline = timeout.saturating_add((timeout / 5).min(Duration::from_secs(2)));
    let value = match client
        .request_cancellable(method, params, deadline, cancellation(cancel))
        .await
    {
        Ok(value) => value?,
        Err(error) => return Some(Err(error)),
    };
    Some(
        serde_json::from_value(value)
            .map_err(|error| ClientError::Malformed(format!("invalid {method} result: {error}"))),
    )
}

async fn cancellation(cancel: Option<&Cancellation>) {
    let Some(token) = cancel else {
        return std::future::pending().await;
    };
    while !token.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Transfers have a separate session-level cancellation protocol.
async fn wait_for_request<F: std::future::Future>(
    future: F,
    cancel: Option<&Cancellation>,
) -> Option<F::Output> {
    if cancel.is_some_and(Cancellation::is_cancelled) {
        return None;
    }
    tokio::select! {
        biased;
        output = future => Some(output),
        _ = cancellation(cancel) => None,
    }
}

fn timeout_millis(timeout: Duration) -> u64 {
    u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX)
}

fn search_options_to_protocol(options: SearchOptions) -> SearchOptionsParams {
    SearchOptionsParams {
        fuzzy: options.fuzzy,
        refresh_index: options.refresh_index,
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
    RemoteContentResult {
        files: group_remote_hits(result.hits),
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
mod tests {
    use super::*;
    use cob_server_protocol::FileSearchHit;
    use std::collections::HashMap;
    use std::sync::Mutex;

    use cob_server_protocol::{
        ClientMessage, DownloadBeginResult, DownloadCancelParams, DownloadChunkParams,
        DownloadFinishParams, DownloadStatusParams, DownloadStatusResult, EventRecord, FileChunk,
        FilesChangedPayload, GitBranchEntry, GitChangedPayload, GitCommitEntry, GitFileEntry,
        METHOD_EVENTS_SINCE, METHOD_EVENTS_SUBSCRIBE, METHOD_EVENTS_UNSUBSCRIBE,
        METHOD_FILES_DOWNLOAD_BEGIN, METHOD_FILES_DOWNLOAD_CANCEL, METHOD_FILES_DOWNLOAD_CHUNK,
        METHOD_FILES_DOWNLOAD_FINISH, METHOD_FILES_DOWNLOAD_STATUS, METHOD_FILES_UPLOAD_BEGIN,
        METHOD_FILES_UPLOAD_CANCEL, METHOD_FILES_UPLOAD_CHUNK, METHOD_FILES_UPLOAD_FINISH,
        PROTOCOL_VERSION, PlatformInfo, ServerMessage, SubscribeEventsParams,
        SubscribeEventsResult, TOPIC_FILES_CHANGED, TOPIC_GIT_CHANGED, UnsubscribeEventsParams,
        UnsubscribeEventsResult, UploadBeginResult, UploadCancelParams, UploadChunkParams,
        UploadFinishParams, UploadProgress, decode, encode, encode_file_bytes,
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

        let denied = map_protocol_error(
            ProtocolError::new(ErrorCode::PermissionDenied, "拒绝访问"),
            "file",
        );
        assert!(matches!(denied, FsError::PermissionDenied(text) if text == "拒绝访问"));
        let not_dir = map_protocol_error(
            ProtocolError::new(ErrorCode::NotADirectory, "not a directory: file"),
            "fallback",
        );
        assert!(matches!(not_dir, FsError::NotADirectory(path) if path == "file"));
        for code in [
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
        let mut error = ProtocolError::new(ErrorCode::Conflict, "写入冲突");
        error.file_revision = Some(cob_server_protocol::FileRevision {
            current_etag: "new".into(),
            mtime: 42,
            size: 17,
        });
        assert!(matches!(map_protocol_error(error, "file"),
            FsError::Conflict { current_etag, mtime: 42, size: 17 } if current_etag == "new"));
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
                if params.path == "rejected" {
                    return to_value(DeleteFileResult::failed());
                }
                to_value(if params.path == "trashed.txt" {
                    DeleteFileResult::recycled()
                } else {
                    DeleteFileResult::permanent()
                })
            }
            METHOD_FILES_RESTORE_TRASH => {
                let params: RestoreTrashParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                if params.path == "missing" {
                    return Err(ProtocolError::new(
                        ErrorCode::NotFound,
                        "not found: missing",
                    ));
                }
                if params.path == "refused" {
                    return to_value(OperationResult { ok: false });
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
                    context: None,
                    review_id: None,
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
            METHOD_GIT_STAGE => {
                let params: GitPathsParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                if params.paths == ["reject"] {
                    return to_value(OperationResult { ok: false });
                }
                to_value(OperationResult::ok())
            }
            METHOD_GIT_UNSTAGE => {
                let params: GitPathsParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                to_value(OperationResult::ok())
            }
            METHOD_GIT_DISCARD => {
                let params: GitDiscardParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                to_value(OperationResult::ok())
            }
            METHOD_GIT_COMMIT => {
                let params: GitCommitParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                to_value(GitCommitResult {
                    workspace_id: params.workspace_id,
                    hash: "def5678".into(),
                })
            }
            METHOD_GIT_PUSH => {
                let params: GitPushParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                to_value(OperationResult::ok())
            }
            METHOD_GIT_BRANCH_CREATE | METHOD_GIT_BRANCH_SWITCH => {
                let params: GitBranchParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
                to_value(OperationResult::ok())
            }
            METHOD_GIT_BRANCH_DELETE => {
                let params: GitBranchDeleteParams = serde_json::from_value(params).unwrap();
                assert_eq!(params.workspace_id, WORKSPACE_ID);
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

    const UPLOAD_CHUNK_SIZE: u32 = 4;
    const DOWNLOAD_CHUNK_SIZE: u32 = 5;
    const DOWNLOAD_DATA: &[u8] = b"0123456789ab";

    type ScriptReply = (Result<Value, ProtocolError>, Vec<(String, u64, Value)>);

    #[derive(Default)]
    struct ScriptState {
        next_id: u64,
        uploads: HashMap<String, ScriptUpload>,
        downloads: HashMap<String, ScriptDownload>,
    }

    struct ScriptUpload {
        path: String,
        size: Option<u64>,
        data: Vec<u8>,
    }

    struct ScriptDownload {
        path: String,
        data: Vec<u8>,
        transferred: u64,
        failed_once: bool,
    }

    fn is_extended_method(method: &str) -> bool {
        matches!(
            method,
            METHOD_FILES_UPLOAD_BEGIN
                | METHOD_FILES_UPLOAD_CHUNK
                | METHOD_FILES_UPLOAD_FINISH
                | METHOD_FILES_UPLOAD_CANCEL
                | METHOD_FILES_DOWNLOAD_BEGIN
                | METHOD_FILES_DOWNLOAD_STATUS
                | METHOD_FILES_DOWNLOAD_CHUNK
                | METHOD_FILES_DOWNLOAD_FINISH
                | METHOD_FILES_DOWNLOAD_CANCEL
                | METHOD_EVENTS_SUBSCRIBE
                | METHOD_EVENTS_UNSUBSCRIBE
                | METHOD_EVENTS_SINCE
        )
    }

    async fn handle_extended_request(
        method: &str,
        params: Value,
        state: &mut ScriptState,
    ) -> ScriptReply {
        match method {
            METHOD_FILES_UPLOAD_BEGIN => script_upload_begin(params, state),
            METHOD_FILES_UPLOAD_CHUNK => script_upload_chunk(params, state),
            METHOD_FILES_UPLOAD_FINISH => script_upload_finish(params, state),
            METHOD_FILES_UPLOAD_CANCEL => script_upload_cancel(params, state),
            METHOD_FILES_DOWNLOAD_BEGIN => script_download_begin(params, state),
            METHOD_FILES_DOWNLOAD_STATUS => script_download_status(params, state),
            METHOD_FILES_DOWNLOAD_CHUNK => script_download_chunk(params, state).await,
            METHOD_FILES_DOWNLOAD_FINISH => script_download_finish(params, state),
            METHOD_FILES_DOWNLOAD_CANCEL => script_download_cancel(params, state),
            METHOD_EVENTS_SUBSCRIBE => script_events_subscribe(params),
            METHOD_EVENTS_UNSUBSCRIBE => script_events_unsubscribe(params),
            METHOD_EVENTS_SINCE => script_events_since(params),
            _ => unreachable!("not an extended method: {method}"),
        }
    }

    fn script_upload_begin(params: Value, state: &mut ScriptState) -> ScriptReply {
        let params: UploadBeginParams = serde_json::from_value(params).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        if params.path == "stale.txt" {
            return (
                Err(ProtocolError::new(
                    ErrorCode::Conflict,
                    "file changed on disk (etag cur-etag, mtime 99, size 7)",
                )
                .retryable()),
                Vec::new(),
            );
        }
        state.next_id += 1;
        let upload_id = format!("upload-{}", state.next_id);
        let result = UploadBeginResult {
            upload_id: upload_id.clone(),
            workspace_id: params.workspace_id,
            path: params.path.clone(),
            chunk_size: UPLOAD_CHUNK_SIZE,
            size: params.size,
        };
        state.uploads.insert(
            upload_id,
            ScriptUpload {
                path: params.path,
                size: params.size,
                data: Vec::new(),
            },
        );
        (to_value(result), Vec::new())
    }

    fn script_upload_chunk(params: Value, state: &mut ScriptState) -> ScriptReply {
        let params: UploadChunkParams = serde_json::from_value(params).unwrap();
        let Some(upload) = state.uploads.get_mut(&params.upload_id) else {
            return (
                Err(ProtocolError::new(
                    ErrorCode::NotFound,
                    format!("not found: upload session {}", params.upload_id),
                )),
                Vec::new(),
            );
        };
        if params.offset != upload.data.len() as u64 {
            return (
                Err(ProtocolError::new(
                    ErrorCode::InvalidParams,
                    format!(
                        "upload offset {} does not match received {}",
                        params.offset,
                        upload.data.len()
                    ),
                )),
                Vec::new(),
            );
        }
        if upload.path == "reject.bin" && !upload.data.is_empty() {
            return (
                Err(ProtocolError::new(
                    ErrorCode::Internal,
                    "upload chunk rejected",
                )),
                Vec::new(),
            );
        }
        let bytes = match decode_file_bytes(&params.data) {
            Ok(bytes) => bytes,
            Err(error) => return (Err(error), Vec::new()),
        };
        upload.data.extend_from_slice(&bytes);
        if let Some(size) = upload.size
            && upload.data.len() as u64 > size
        {
            return (
                Err(ProtocolError::new(
                    ErrorCode::TooLarge,
                    format!("upload exceeds declared size {size}"),
                )),
                Vec::new(),
            );
        }
        let received = upload.data.len() as u64;
        let result = UploadProgress {
            upload_id: params.upload_id,
            received,
        };
        (to_value(result), Vec::new())
    }

    fn script_upload_finish(params: Value, state: &mut ScriptState) -> ScriptReply {
        let params: UploadFinishParams = serde_json::from_value(params).unwrap();
        assert_eq!(params.idempotency_key, None);
        let Some(upload) = state.uploads.remove(&params.upload_id) else {
            return (
                Err(ProtocolError::new(
                    ErrorCode::NotFound,
                    format!("not found: upload session {}", params.upload_id),
                )),
                Vec::new(),
            );
        };
        if upload.path == "finish-fails.bin" {
            return (
                Err(ProtocolError::new(
                    ErrorCode::Internal,
                    "upload finish failed",
                )),
                Vec::new(),
            );
        }
        if upload
            .size
            .is_some_and(|size| size != upload.data.len() as u64)
        {
            state.uploads.insert(params.upload_id, upload);
            return (
                Err(ProtocolError::new(
                    ErrorCode::InvalidParams,
                    "upload is incomplete",
                )),
                Vec::new(),
            );
        }
        let line_count = upload.data.iter().filter(|byte| **byte == b'\n').count() + 1;
        let result = FileWriteResult {
            workspace_id: WORKSPACE_ID.into(),
            path: upload.path,
            etag: "upload-etag".into(),
            mtime: 3000,
            size: upload.data.len() as u64,
            line_count,
        };
        (to_value(result), Vec::new())
    }

    fn script_upload_cancel(params: Value, state: &mut ScriptState) -> ScriptReply {
        let params: UploadCancelParams = serde_json::from_value(params).unwrap();
        state.uploads.remove(&params.upload_id);
        (to_value(OperationResult::ok()), Vec::new())
    }

    fn script_download_begin(params: Value, state: &mut ScriptState) -> ScriptReply {
        let params: DownloadBeginParams = serde_json::from_value(params).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        if params.path == "missing.bin" {
            return (
                Err(ProtocolError::new(
                    ErrorCode::NotFound,
                    "not found: missing.bin",
                )),
                Vec::new(),
            );
        }
        let data = if params.path == "empty.bin" {
            Vec::new()
        } else {
            DOWNLOAD_DATA.to_vec()
        };
        let etag = match params.path.as_str() {
            "broken.bin" => "broken-etag",
            "bad-data.bin" => "bad-etag",
            "finish-fails.bin" => "finish-etag",
            "empty.bin" => "empty-etag",
            _ => "download-etag",
        };
        state.next_id += 1;
        let download_id = format!("download-{}", state.next_id);
        let result = DownloadBeginResult {
            download_id: download_id.clone(),
            workspace_id: params.workspace_id,
            path: params.path.clone(),
            size: data.len() as u64,
            mtime: 4000,
            etag: etag.into(),
            chunk_size: DOWNLOAD_CHUNK_SIZE,
        };
        state.downloads.insert(
            download_id,
            ScriptDownload {
                path: params.path,
                data,
                transferred: 0,
                failed_once: false,
            },
        );
        (to_value(result), Vec::new())
    }

    fn script_download_status(params: Value, state: &mut ScriptState) -> ScriptReply {
        let params: DownloadStatusParams = serde_json::from_value(params).unwrap();
        let Some(session) = state.downloads.get(&params.download_id) else {
            return (
                Err(ProtocolError::new(
                    ErrorCode::NotFound,
                    format!("not found: download session {}", params.download_id),
                )),
                Vec::new(),
            );
        };
        let result = DownloadStatusResult {
            download_id: params.download_id,
            workspace_id: WORKSPACE_ID.into(),
            path: session.path.clone(),
            transferred: session.transferred,
            size: session.data.len() as u64,
            chunk_size: DOWNLOAD_CHUNK_SIZE,
        };
        (to_value(result), Vec::new())
    }

    async fn script_download_chunk(params: Value, state: &mut ScriptState) -> ScriptReply {
        let params: DownloadChunkParams = serde_json::from_value(params).unwrap();
        let Some(session) = state.downloads.get_mut(&params.download_id) else {
            return (
                Err(ProtocolError::new(
                    ErrorCode::NotFound,
                    format!("not found: download session {}", params.download_id),
                )),
                Vec::new(),
            );
        };
        if session.path == "slow-resume.bin" && params.offset == 10 {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if session.path == "broken.bin" && params.offset > 0 {
            return (
                Err(ProtocolError::new(
                    ErrorCode::Conflict,
                    "file changed on disk (etag fresh-etag, mtime 5, size 12)",
                )
                .retryable()),
                Vec::new(),
            );
        }
        if session.path == "resume-retry.bin" && !session.failed_once {
            session.failed_once = true;
            return (
                Err(ProtocolError::new(
                    ErrorCode::Internal,
                    "transient chunk failure",
                )),
                Vec::new(),
            );
        }
        if session.path == "bad-data.bin" {
            let chunk = FileChunk {
                download_id: params.download_id,
                offset: params.offset,
                data: "not-base64!!".into(),
                eof: false,
            };
            return (to_value(chunk), Vec::new());
        }
        if params.length == 0 || params.offset > session.data.len() as u64 {
            return (
                Err(ProtocolError::new(
                    ErrorCode::InvalidParams,
                    "invalid download range",
                )),
                Vec::new(),
            );
        }
        let start = params.offset as usize;
        let end = start
            .saturating_add(params.length as usize)
            .min(session.data.len());
        let data = encode_file_bytes(&session.data[start..end]);
        let received = (end - start) as u64;
        session.transferred = session.transferred.saturating_add(received);
        let chunk = FileChunk {
            download_id: params.download_id,
            offset: params.offset,
            data,
            eof: end >= session.data.len(),
        };
        (to_value(chunk), Vec::new())
    }

    fn script_download_finish(params: Value, state: &mut ScriptState) -> ScriptReply {
        let params: DownloadFinishParams = serde_json::from_value(params).unwrap();
        let Some(session) = state.downloads.remove(&params.download_id) else {
            return (
                Err(ProtocolError::new(
                    ErrorCode::NotFound,
                    format!("not found: download session {}", params.download_id),
                )),
                Vec::new(),
            );
        };
        if session.path == "finish-fails.bin" {
            return (
                Err(ProtocolError::new(
                    ErrorCode::Internal,
                    "download finish failed",
                )),
                Vec::new(),
            );
        }
        (to_value(OperationResult::ok()), Vec::new())
    }

    fn script_download_cancel(params: Value, state: &mut ScriptState) -> ScriptReply {
        let params: DownloadCancelParams = serde_json::from_value(params).unwrap();
        state.downloads.remove(&params.download_id);
        (to_value(OperationResult::ok()), Vec::new())
    }

    fn script_events_subscribe(params: Value) -> ScriptReply {
        let params: SubscribeEventsParams = serde_json::from_value(params).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        let result = SubscribeEventsResult {
            workspace_id: params.workspace_id,
            generation: 11,
            seq: 40,
        };
        let events = vec![
            (
                TOPIC_FILES_CHANGED.to_string(),
                41,
                serde_json::to_value(FilesChangedPayload {
                    workspace_id: WORKSPACE_ID.into(),
                    generation: 11,
                    paths: vec!["src/lib.rs".into()],
                    tree_paths: Vec::new(),
                    overflow: false,
                    git_changed: true,
                })
                .unwrap(),
            ),
            (
                TOPIC_GIT_CHANGED.to_string(),
                42,
                serde_json::to_value(GitChangedPayload {
                    workspace_id: "other-ws".into(),
                    generation: 1,
                })
                .unwrap(),
            ),
            (
                TOPIC_GIT_CHANGED.to_string(),
                43,
                serde_json::to_value(GitChangedPayload {
                    workspace_id: WORKSPACE_ID.into(),
                    generation: 12,
                })
                .unwrap(),
            ),
        ];
        (to_value(result), events)
    }

    fn script_events_unsubscribe(params: Value) -> ScriptReply {
        let params: UnsubscribeEventsParams = serde_json::from_value(params).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        let UnsubscribeEventsParams {
            workspace_id,
            topics,
        } = params;
        let result = UnsubscribeEventsResult {
            workspace_id,
            unsubscribed: topics.is_empty(),
            removed_topics: topics,
        };
        (to_value(result), Vec::new())
    }

    fn script_events_since(params: Value) -> ScriptReply {
        let params: EventsSinceParams = serde_json::from_value(params).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        let reset = params.after_seq < 5;
        let events = if reset {
            Vec::new()
        } else {
            vec![EventRecord {
                topic: TOPIC_FILES_CHANGED.into(),
                seq: 41,
                payload: serde_json::to_value(FilesChangedPayload {
                    workspace_id: WORKSPACE_ID.into(),
                    generation: 11,
                    paths: vec!["src/lib.rs".into()],
                    tree_paths: vec!["src/new.rs".into()],
                    overflow: true,
                    git_changed: false,
                })
                .unwrap(),
            }]
        };
        let result = EventsSinceResult {
            workspace_id: params.workspace_id,
            generation: 11,
            seq: 43,
            events,
            reset,
        };
        (to_value(result), Vec::new())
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
        let mut state = ScriptState::default();
        while let Some(frame) = read_wire(&mut reader).await {
            match decode::<ClientMessage>(&frame).unwrap() {
                ClientMessage::Request { id, method, params } => {
                    let (result, events) = if is_extended_method(&method) {
                        requests
                            .lock()
                            .unwrap()
                            .push((method.clone(), params.clone()));
                        if let Some(error) = failures.get(&method) {
                            (Err(error.clone()), Vec::new())
                        } else {
                            handle_extended_request(&method, params, &mut state).await
                        }
                    } else {
                        (
                            handle_request(&method, params, &requests, &failures).await,
                            Vec::new(),
                        )
                    };
                    let reply = match result {
                        Ok(result) => ServerMessage::response_ok(id, result),
                        Err(error) => ServerMessage::response_err(id, error),
                    };
                    send_message(&mut write_half, &reply).await;
                    for (topic, seq, payload) in events {
                        send_message(
                            &mut write_half,
                            &ServerMessage::Event {
                                topic,
                                seq,
                                payload,
                            },
                        )
                        .await;
                    }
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

    #[tokio::test]
    async fn cloned_server_backends_share_one_protocol_client() {
        let (fs, _requests, _server) = open_test_fs().await;
        let cloned = fs.clone();

        assert!(
            Arc::ptr_eq(&fs.client(), &cloned.client()),
            "workspace clones must reuse the same handshaken server client"
        );
        assert_eq!(cloned.client().welcome().server_version, "0.2.4");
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
        assert!(!delete.trash);
        assert_eq!(delete.idempotency_key, None);

        let not_empty = fs.delete("dir", false, true).resolve().await.unwrap_err();
        assert!(matches!(not_empty, FsError::NotEmpty(path) if path == "dir"));
        let delete: DeleteFileParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DELETE)).unwrap();
        assert_eq!(delete.path, "dir");
        assert!(!delete.recursive);
        assert!(delete.trash);

        assert_eq!(
            fs.delete("trashed.txt", false, true)
                .resolve()
                .await
                .unwrap(),
            DeleteOutcome::Recycled
        );
        let delete: DeleteFileParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DELETE)).unwrap();
        assert_eq!(delete.path, "trashed.txt");
        assert!(delete.trash);

        assert_eq!(
            fs.delete("file.txt", false, false).resolve().await.unwrap(),
            DeleteOutcome::Permanent
        );
        let delete: DeleteFileParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DELETE)).unwrap();
        assert_eq!(delete.path, "file.txt");
        assert!(!delete.trash);

        let rejected = fs
            .delete("rejected", false, true)
            .resolve()
            .await
            .unwrap_err();
        match rejected {
            FsError::Io(message) => assert!(message.contains("delete")),
            other => panic!("expected Io error, got {other:?}"),
        }

        let missing = fs
            .delete("missing", true, false)
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(missing, FsError::NotFound(path) if path == "missing"));
    }

    #[tokio::test]
    async fn restore_trash_requests_operation_and_maps_errors() {
        let (fs, requests, _server) = open_test_fs().await;

        fs.restore_trash("docs/note.txt").resolve().await.unwrap();
        let params: RestoreTrashParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_RESTORE_TRASH)).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        assert_eq!(params.path, "docs/note.txt");

        let missing = fs.restore_trash("missing").resolve().await.unwrap_err();
        assert!(matches!(missing, FsError::NotFound(path) if path == "missing"));

        let refused = fs.restore_trash("refused").resolve().await.unwrap_err();
        match refused {
            FsError::Io(message) => assert!(message.contains("restore")),
            other => panic!("expected Io error, got {other:?}"),
        }

        let failures = HashMap::from([(
            METHOD_FILES_RESTORE_TRASH.to_string(),
            ProtocolError::new(
                ErrorCode::Unsupported,
                "not supported: the system trash is not writable for /srv/project/a.txt",
            ),
        )]);
        let (fs, _requests, _server) = open_fs_with_failures(failures).await;
        let unavailable = fs.restore_trash("a.txt").resolve().await.unwrap_err();
        assert!(matches!(unavailable, FsError::Unsupported(operation)
                if operation.starts_with("the system trash is not writable")));
    }

    fn sample_search_options() -> SearchOptions {
        SearchOptions {
            fuzzy: true,
            refresh_index: true,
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
            fuzzy: true,
            refresh_index: true,
            case_sensitive: true,
            regex: true,
            whole_word: true,
            smart_case: true,
            hidden: true,
            limit: 7,
            // The explicit desktop timeout (5s in these tests) replaces the
            // caller's `SearchOptions::timeout_ms` (1234), like Local/Remote.
            timeout_ms: 5_000,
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
        assert_eq!(params.options.timeout_ms, 5_000);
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
        assert_eq!(result.files[0].hits[0].location().range, 6..12);
        assert_eq!(result.files[0].hits[0].location().matched, "needle");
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
        assert_eq!(params.options.timeout_ms, 5_000);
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
        let slow: Vec<FilesSearchParams> = params_for(&requests, METHOD_FILES_SEARCH);
        assert_eq!(slow.len(), 1);
        assert_eq!(slow[0].query, "slow");
        // SearchOptions::default() has timeout_ms 2000; the explicit 20ms
        // desktop timeout replaces it on the wire.
        assert_eq!(slow[0].options.timeout_ms, 20);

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

        let log = fs.git_log(7, 0).resolve().await.unwrap();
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
        let log = fs.git_log(0, 0).resolve().await.unwrap_err();
        assert!(matches!(log, FsError::BadPath(path) if path == WORKSPACE_ROOT));
        let show = fs.git_show("abc1234").resolve().await.unwrap_err();
        assert!(
            matches!(show, FsError::PermissionDenied(message) if message == "permission denied")
        );
        let branches = fs.git_branches().resolve().await.unwrap_err();
        assert!(matches!(branches, FsError::Io(message) if message == "boom"));
    }

    #[tokio::test]
    async fn git_stage_unstage_and_discard_round_trip() {
        let (fs, requests, _server) = open_test_fs().await;

        fs.git_stage(vec!["src/a.rs".into(), "src/b.rs".into()], false)
            .resolve()
            .await
            .unwrap();
        fs.git_stage(Vec::new(), true).resolve().await.unwrap();
        fs.git_unstage(vec!["src/a.rs".into()], false)
            .resolve()
            .await
            .unwrap();
        fs.git_unstage(Vec::new(), true).resolve().await.unwrap();
        fs.git_discard(vec!["src/a.rs".into()], false)
            .resolve()
            .await
            .unwrap();
        fs.git_discard(vec!["src/a.rs".into(), "src/b.rs".into()], true)
            .resolve()
            .await
            .unwrap();

        assert_eq!(method_count(&requests, "git.stage"), 2);
        assert_eq!(method_count(&requests, "git.unstage"), 2);
        assert_eq!(method_count(&requests, "git.discard"), 2);

        let stages: Vec<GitPathsParams> = params_for(&requests, "git.stage");
        assert_eq!(stages.len(), 2);
        assert_eq!(stages[0].workspace_id, WORKSPACE_ID);
        assert_eq!(stages[0].paths, vec!["src/a.rs", "src/b.rs"]);
        assert!(!stages[0].all);
        assert_eq!(stages[0].idempotency_key, None);
        assert!(stages[1].paths.is_empty());
        assert!(stages[1].all);
        let raw_stage = last_params(&requests, METHOD_GIT_STAGE);
        assert_eq!(raw_stage["paths"], serde_json::json!([]));
        assert_eq!(raw_stage["all"], serde_json::json!(true));
        assert!(raw_stage.get("idempotency_key").is_none());

        let unstages: Vec<GitPathsParams> = params_for(&requests, "git.unstage");
        assert_eq!(unstages.len(), 2);
        assert_eq!(unstages[0].paths, vec!["src/a.rs"]);
        assert!(!unstages[0].all);
        assert!(unstages[1].paths.is_empty());
        assert!(unstages[1].all);
        assert_eq!(unstages[0].idempotency_key, None);

        let discards: Vec<GitDiscardParams> = params_for(&requests, "git.discard");
        assert_eq!(discards.len(), 2);
        assert_eq!(discards[0].paths, vec!["src/a.rs"]);
        assert!(!discards[0].staged);
        assert_eq!(discards[1].paths, vec!["src/a.rs", "src/b.rs"]);
        assert!(discards[1].staged);
        let raw_discard = last_params(&requests, METHOD_GIT_DISCARD);
        assert_eq!(raw_discard["staged"], serde_json::json!(true));
        assert!(raw_discard.get("idempotency_key").is_none());

        let rejected = fs
            .git_stage(vec!["reject".into()], false)
            .resolve()
            .await
            .unwrap_err();
        assert!(
            matches!(rejected, FsError::Io(message) if message == "server did not complete stage")
        );
        assert_eq!(method_count(&requests, "git.stage"), 3);
    }

    #[tokio::test]
    async fn git_commit_push_and_branch_writes_round_trip() {
        let (fs, requests, _server) = open_test_fs().await;

        let commit = fs
            .git_commit(
                "feat: add git writes",
                CommitOptions {
                    amend: true,
                    all: true,
                    sign_off: true,
                    no_verify: true,
                    allow_empty: true,
                },
            )
            .resolve()
            .await
            .unwrap();
        assert_eq!(commit.workspace_id, WORKSPACE_ID);
        assert_eq!(commit.hash, "def5678");
        let plain = fs
            .git_commit("plain", CommitOptions::default())
            .resolve()
            .await
            .unwrap();
        assert_eq!(plain.workspace_id, WORKSPACE_ID);
        assert_eq!(plain.hash, "def5678");

        fs.git_push().resolve().await.unwrap();
        fs.git_branch_create("feature/x").resolve().await.unwrap();
        fs.git_branch_switch("main").resolve().await.unwrap();
        fs.git_branch_delete("old", false).resolve().await.unwrap();
        fs.git_branch_delete("old", true).resolve().await.unwrap();

        assert_eq!(method_count(&requests, "git.commit"), 2);
        assert_eq!(method_count(&requests, "git.push"), 1);
        assert_eq!(method_count(&requests, "git.branch.create"), 1);
        assert_eq!(method_count(&requests, "git.branch.switch"), 1);
        assert_eq!(method_count(&requests, "git.branch.delete"), 2);

        let commits: Vec<GitCommitParams> = params_for(&requests, "git.commit");
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].workspace_id, WORKSPACE_ID);
        assert_eq!(commits[0].message, "feat: add git writes");
        assert!(commits[0].amend);
        assert!(commits[0].all);
        assert!(commits[0].sign_off);
        assert!(commits[0].no_verify);
        assert!(commits[0].allow_empty);
        assert_eq!(commits[0].idempotency_key, None);
        assert_eq!(commits[1].message, "plain");
        assert!(!commits[1].amend);
        assert!(!commits[1].all);
        assert!(!commits[1].sign_off);
        assert!(!commits[1].no_verify);
        assert!(!commits[1].allow_empty);
        let raw_commit = last_params(&requests, METHOD_GIT_COMMIT);
        assert_eq!(raw_commit["message"], serde_json::json!("plain"));
        assert_eq!(raw_commit["amend"], serde_json::json!(false));
        assert!(raw_commit.get("idempotency_key").is_none());

        let pushes: Vec<GitPushParams> = params_for(&requests, "git.push");
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0].workspace_id, WORKSPACE_ID);
        assert_eq!(pushes[0].idempotency_key, None);
        assert!(
            last_params(&requests, METHOD_GIT_PUSH)
                .get("idempotency_key")
                .is_none()
        );

        let created: Vec<GitBranchParams> = params_for(&requests, "git.branch.create");
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].workspace_id, WORKSPACE_ID);
        assert_eq!(created[0].name, "feature/x");
        assert_eq!(created[0].idempotency_key, None);
        let switched: Vec<GitBranchParams> = params_for(&requests, "git.branch.switch");
        assert_eq!(switched.len(), 1);
        assert_eq!(switched[0].workspace_id, WORKSPACE_ID);
        assert_eq!(switched[0].name, "main");
        assert_eq!(switched[0].idempotency_key, None);

        let deleted: Vec<GitBranchDeleteParams> = params_for(&requests, "git.branch.delete");
        assert_eq!(deleted.len(), 2);
        assert_eq!(deleted[0].workspace_id, WORKSPACE_ID);
        assert_eq!(deleted[0].name, "old");
        assert!(!deleted[0].force);
        assert_eq!(deleted[0].idempotency_key, None);
        assert_eq!(deleted[1].name, "old");
        assert!(deleted[1].force);
        let raw_delete = last_params(&requests, METHOD_GIT_BRANCH_DELETE);
        assert_eq!(raw_delete["name"], serde_json::json!("old"));
        assert_eq!(raw_delete["force"], serde_json::json!(true));
        assert!(raw_delete.get("idempotency_key").is_none());
    }

    #[tokio::test]
    async fn git_write_errors_map_to_fs_errors() {
        let failures = HashMap::from([
            (
                METHOD_GIT_STAGE.to_string(),
                ProtocolError::new(ErrorCode::NotARepository, "not a git repository"),
            ),
            (
                METHOD_GIT_UNSTAGE.to_string(),
                ProtocolError::new(ErrorCode::InvalidParams, "git path is empty"),
            ),
            (
                METHOD_GIT_DISCARD.to_string(),
                ProtocolError::new(ErrorCode::Conflict, "working tree conflict"),
            ),
            (
                METHOD_GIT_COMMIT.to_string(),
                ProtocolError::new(ErrorCode::InvalidParams, "commit message is empty"),
            ),
            (
                METHOD_GIT_PUSH.to_string(),
                ProtocolError::new(ErrorCode::Conflict, "non-fast-forward"),
            ),
            (
                METHOD_GIT_BRANCH_CREATE.to_string(),
                ProtocolError::new(ErrorCode::InvalidParams, "invalid branch name"),
            ),
            (
                METHOD_GIT_BRANCH_SWITCH.to_string(),
                ProtocolError::new(ErrorCode::NotARepository, "not a git repository"),
            ),
            (
                METHOD_GIT_BRANCH_DELETE.to_string(),
                ProtocolError::new(ErrorCode::Conflict, "branch is not fully merged"),
            ),
        ]);
        let (fs, _requests, _server) = open_fs_with_failures(failures).await;

        let stage = fs
            .git_stage(vec!["src/a.rs".into()], false)
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(stage, FsError::Io(message) if message == "not a git repository"));
        let unstage = fs
            .git_unstage(Vec::new(), true)
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(unstage, FsError::BadPath(path) if path == WORKSPACE_ROOT));
        let discard = fs
            .git_discard(vec!["src/a.rs".into()], false)
            .resolve()
            .await
            .unwrap_err();
        assert!(
            matches!(discard, FsError::Conflict { current_etag, mtime, size }
                if current_etag == "working tree conflict" && mtime == 0 && size == 0)
        );
        let commit = fs
            .git_commit("", CommitOptions::default())
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(commit, FsError::BadPath(path) if path == WORKSPACE_ROOT));
        let push = fs.git_push().resolve().await.unwrap_err();
        assert!(
            matches!(push, FsError::Conflict { current_etag, mtime, size }
                if current_etag == "non-fast-forward" && mtime == 0 && size == 0)
        );
        let create = fs
            .git_branch_create("bad name")
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(create, FsError::BadPath(path) if path == WORKSPACE_ROOT));
        let switch = fs.git_branch_switch("main").resolve().await.unwrap_err();
        assert!(matches!(switch, FsError::Io(message) if message == "not a git repository"));
        let delete = fs
            .git_branch_delete("old", false)
            .resolve()
            .await
            .unwrap_err();
        assert!(
            matches!(delete, FsError::Conflict { current_etag, mtime, size }
                if current_etag == "branch is not fully merged" && mtime == 0 && size == 0)
        );
    }

    fn method_count(requests: &RequestLog, method: &str) -> usize {
        requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == method)
            .count()
    }

    fn params_for<T: for<'de> serde::Deserialize<'de>>(
        requests: &RequestLog,
        method: &str,
    ) -> Vec<T> {
        requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == method)
            .map(|(_, params)| serde_json::from_value(params.clone()).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn event_subscription_filters_and_replays_events() {
        let (fs, requests, _server) = open_test_fs().await;
        let topics = vec![
            TOPIC_FILES_CHANGED.to_string(),
            TOPIC_GIT_CHANGED.to_string(),
        ];
        let mut handle = fs.subscribe_events(topics.clone()).resolve().await.unwrap();
        assert_eq!(handle.workspace_id(), WORKSPACE_ID);
        assert_eq!(handle.generation(), 11);
        assert_eq!(handle.last_seq(), 40);
        assert_eq!(handle.topics(), topics.as_slice());
        let params: SubscribeEventsParams =
            serde_json::from_value(last_params(&requests, METHOD_EVENTS_SUBSCRIBE)).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        assert_eq!(params.topics, topics);

        let first = handle.recv().await.expect("files.changed event");
        assert_eq!(first.topic, TOPIC_FILES_CHANGED);
        assert_eq!(first.seq, 41);
        let changed: FilesChangedPayload = serde_json::from_value(first.payload).unwrap();
        assert_eq!(changed.workspace_id, WORKSPACE_ID);
        assert_eq!(changed.paths, vec!["src/lib.rs".to_string()]);
        assert!(changed.git_changed);
        assert_eq!(handle.last_seq(), 41);

        // An event addressed to another workspace on the shared connection is
        // skipped before the matching git.changed event is delivered.
        let second = handle.recv().await.expect("git.changed event");
        assert_eq!(second.topic, TOPIC_GIT_CHANGED);
        assert_eq!(second.seq, 43);
        let git: GitChangedPayload = serde_json::from_value(second.payload).unwrap();
        assert_eq!(git.workspace_id, WORKSPACE_ID);
        assert_eq!(git.generation, 12);
        assert_eq!(handle.last_seq(), 43);
        assert!(handle.try_recv().is_none());

        let unsubscribed = handle
            .unsubscribe(vec![TOPIC_GIT_CHANGED.to_string()])
            .resolve()
            .await
            .unwrap();
        assert!(!unsubscribed.unsubscribed);
        assert_eq!(
            unsubscribed.removed_topics,
            vec![TOPIC_GIT_CHANGED.to_string()]
        );
        let params: UnsubscribeEventsParams =
            serde_json::from_value(last_params(&requests, METHOD_EVENTS_UNSUBSCRIBE)).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        assert_eq!(params.topics, vec![TOPIC_GIT_CHANGED.to_string()]);

        let replay = handle
            .events_since(40, vec![TOPIC_FILES_CHANGED.to_string()])
            .resolve()
            .await
            .unwrap();
        assert!(!replay.reset);
        assert_eq!(replay.generation, 11);
        assert_eq!(replay.seq, 43);
        assert_eq!(replay.events.len(), 1);
        assert_eq!(replay.events[0].topic, TOPIC_FILES_CHANGED);
        assert_eq!(replay.events[0].seq, 41);
        let record: FilesChangedPayload =
            serde_json::from_value(replay.events[0].payload.clone()).unwrap();
        assert!(record.overflow);
        assert_eq!(record.tree_paths, vec!["src/new.rs".to_string()]);
        let params: EventsSinceParams =
            serde_json::from_value(last_params(&requests, METHOD_EVENTS_SINCE)).unwrap();
        assert_eq!(params.workspace_id, WORKSPACE_ID);
        assert_eq!(params.after_seq, 40);
        assert_eq!(params.topics, vec![TOPIC_FILES_CHANGED.to_string()]);

        let reset = handle.events_since(4, Vec::new()).resolve().await.unwrap();
        assert!(reset.reset);
        assert!(reset.events.is_empty());

        let all = fs.unsubscribe_events(Vec::new()).resolve().await.unwrap();
        assert!(all.unsubscribed);
        assert!(all.removed_topics.is_empty());
        let direct = fs
            .events_since(40, vec![TOPIC_FILES_CHANGED.to_string()])
            .resolve()
            .await
            .unwrap();
        assert_eq!(direct.events.len(), 1);
    }

    #[tokio::test]
    async fn upload_bytes_streams_chunks_and_reports_progress() {
        let (fs, requests, _server) = open_test_fs().await;
        let progress = Arc::new(Mutex::new(Vec::new()));
        let seen = progress.clone();
        let written = fs
            .upload_bytes(
                "data.bin",
                b"0123456789",
                Some("old-etag"),
                false,
                None,
                move |done, total| seen.lock().unwrap().push((done, total)),
            )
            .resolve()
            .await
            .unwrap();
        assert_eq!(written.etag, "upload-etag");
        assert_eq!(written.mtime, 3000);
        assert_eq!(written.size, 10);
        assert_eq!(written.line_count, 1);
        assert_eq!(*progress.lock().unwrap(), vec![(4, 10), (8, 10), (10, 10)]);

        let begin: UploadBeginParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_UPLOAD_BEGIN)).unwrap();
        assert_eq!(begin.workspace_id, WORKSPACE_ID);
        assert_eq!(begin.path, "data.bin");
        assert_eq!(begin.size, Some(10));
        assert_eq!(begin.expected_etag.as_deref(), Some("old-etag"));
        assert!(!begin.force);
        assert_eq!(begin.idempotency_key, None);

        let chunks: Vec<UploadChunkParams> = params_for(&requests, METHOD_FILES_UPLOAD_CHUNK);
        assert_eq!(chunks.len(), 3);
        assert_eq!(
            chunks.iter().map(|chunk| chunk.offset).collect::<Vec<_>>(),
            vec![0, 4, 8]
        );
        let payloads: Vec<Vec<u8>> = chunks
            .iter()
            .map(|chunk| decode_file_bytes(&chunk.data).unwrap())
            .collect();
        assert_eq!(
            payloads,
            vec![b"0123".to_vec(), b"4567".to_vec(), b"89".to_vec()]
        );
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.upload_id == chunks[0].upload_id)
        );
        assert!(chunks.iter().all(|chunk| chunk.idempotency_key.is_none()));

        let finish: UploadFinishParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_UPLOAD_FINISH)).unwrap();
        assert_eq!(finish.upload_id, chunks[0].upload_id);
        assert_eq!(finish.idempotency_key, None);
        assert_eq!(method_count(&requests, METHOD_FILES_UPLOAD_CANCEL), 0);
    }

    #[tokio::test]
    async fn upload_cancellation_and_failures_cancel_the_session() {
        let (fs, requests, _server) = open_test_fs().await;

        let pre = Cancellation::new();
        pre.cancel();
        let pre_error = fs
            .upload_bytes("pre.bin", b"abc", None, false, Some(pre), |_, _| {})
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(pre_error, FsError::Io(message) if message == "transfer cancelled"));
        assert_eq!(method_count(&requests, METHOD_FILES_UPLOAD_BEGIN), 0);
        assert_eq!(method_count(&requests, METHOD_FILES_UPLOAD_CANCEL), 0);

        let token = Cancellation::new();
        let callback_token = token.clone();
        let progress = Arc::new(Mutex::new(Vec::new()));
        let seen = progress.clone();
        let cancelled = fs
            .upload_bytes(
                "cancel.bin",
                b"0123456789",
                None,
                true,
                Some(token),
                move |done, total| {
                    seen.lock().unwrap().push((done, total));
                    callback_token.cancel();
                },
            )
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(cancelled, FsError::Io(message) if message == "transfer cancelled"));
        assert_eq!(*progress.lock().unwrap(), vec![(4, 10)]);
        assert_eq!(method_count(&requests, METHOD_FILES_UPLOAD_CHUNK), 1);
        assert_eq!(method_count(&requests, METHOD_FILES_UPLOAD_FINISH), 0);
        let chunk: UploadChunkParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_UPLOAD_CHUNK)).unwrap();
        let cancel: UploadCancelParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_UPLOAD_CANCEL)).unwrap();
        assert_eq!(cancel.upload_id, chunk.upload_id);

        let rejected = fs
            .upload_bytes("reject.bin", b"0123456789", None, false, None, |_, _| {})
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(rejected, FsError::Io(message) if message == "upload chunk rejected"));
        assert_eq!(method_count(&requests, METHOD_FILES_UPLOAD_CHUNK), 3);
        assert_eq!(method_count(&requests, METHOD_FILES_UPLOAD_FINISH), 0);
        let chunks: Vec<UploadChunkParams> = params_for(&requests, METHOD_FILES_UPLOAD_CHUNK);
        assert_ne!(chunks[0].upload_id, chunks[1].upload_id);
        assert_eq!(chunks[1].upload_id, chunks[2].upload_id);
        let cancels: Vec<UploadCancelParams> = params_for(&requests, METHOD_FILES_UPLOAD_CANCEL);
        assert_eq!(cancels.len(), 2);
        assert_eq!(cancels[1].upload_id, chunks[1].upload_id);

        let finish_failed = fs
            .upload_bytes("finish-fails.bin", b"done", None, false, None, |_, _| {})
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(finish_failed, FsError::Io(message) if message == "upload finish failed"));
        assert_eq!(method_count(&requests, METHOD_FILES_UPLOAD_FINISH), 1);
        assert_eq!(method_count(&requests, METHOD_FILES_UPLOAD_CANCEL), 3);

        let stale = fs
            .upload_bytes("stale.txt", b"x", Some("old"), false, None, |_, _| {})
            .resolve()
            .await
            .unwrap_err();
        match stale {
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
        assert_eq!(method_count(&requests, METHOD_FILES_UPLOAD_CANCEL), 3);
    }

    #[tokio::test]
    async fn download_bytes_streams_chunks_and_reports_progress() {
        let (fs, requests, _server) = open_test_fs().await;
        let progress = Arc::new(Mutex::new(Vec::new()));
        let seen = progress.clone();
        let file = fs
            .download_bytes("blob.bin", None, move |done, total| {
                seen.lock().unwrap().push((done, total))
            })
            .resolve()
            .await
            .unwrap();
        assert_eq!(file.path, "blob.bin");
        assert_eq!(file.bytes, DOWNLOAD_DATA_FOR_TEST);
        assert_eq!(file.etag, "download-etag");
        assert_eq!(file.mtime, 4000);
        assert_eq!(file.size, 12);
        assert_eq!(*progress.lock().unwrap(), vec![(5, 12), (10, 12), (12, 12)]);

        let begin: DownloadBeginParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DOWNLOAD_BEGIN)).unwrap();
        assert_eq!(begin.workspace_id, WORKSPACE_ID);
        assert_eq!(begin.path, "blob.bin");
        let chunks: Vec<DownloadChunkParams> = params_for(&requests, METHOD_FILES_DOWNLOAD_CHUNK);
        assert_eq!(
            chunks.iter().map(|chunk| chunk.offset).collect::<Vec<_>>(),
            vec![0, 5, 10]
        );
        assert_eq!(
            chunks.iter().map(|chunk| chunk.length).collect::<Vec<_>>(),
            vec![5, 5, 2]
        );
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.download_id == chunks[0].download_id)
        );
        let finish: DownloadFinishParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DOWNLOAD_FINISH)).unwrap();
        assert_eq!(finish.download_id, chunks[0].download_id);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 0);

        let empty_calls = Arc::new(Mutex::new(0usize));
        let seen_calls = empty_calls.clone();
        let empty = fs
            .download_bytes("empty.bin", None, move |_, _| {
                *seen_calls.lock().unwrap() += 1;
            })
            .resolve()
            .await
            .unwrap();
        assert!(empty.bytes.is_empty());
        assert_eq!(empty.size, 0);
        assert_eq!(empty.etag, "empty-etag");
        assert_eq!(*empty_calls.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn download_cancellation_and_failures_cancel_the_session() {
        let (fs, requests, _server) = open_test_fs().await;

        let pre = Cancellation::new();
        pre.cancel();
        let pre_error = fs
            .download_bytes("pre.bin", Some(pre), |_, _| {})
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(pre_error, FsError::Io(message) if message == "transfer cancelled"));
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_BEGIN), 0);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 0);

        let token = Cancellation::new();
        let callback_token = token.clone();
        let progress = Arc::new(Mutex::new(Vec::new()));
        let seen = progress.clone();
        let cancelled = fs
            .download_bytes("cancel.bin", Some(token), move |done, total| {
                seen.lock().unwrap().push((done, total));
                callback_token.cancel();
            })
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(cancelled, FsError::Io(message) if message == "transfer cancelled"));
        assert_eq!(*progress.lock().unwrap(), vec![(5, 12)]);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CHUNK), 1);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_FINISH), 0);
        let chunk: DownloadChunkParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DOWNLOAD_CHUNK)).unwrap();
        let cancel: DownloadCancelParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DOWNLOAD_CANCEL)).unwrap();
        assert_eq!(cancel.download_id, chunk.download_id);

        let broken = fs
            .download_bytes("broken.bin", None, |_, _| {})
            .resolve()
            .await
            .unwrap_err();
        match broken {
            FsError::Conflict {
                current_etag,
                mtime,
                size,
            } => {
                assert_eq!(current_etag, "fresh-etag");
                assert_eq!(mtime, 5);
                assert_eq!(size, 12);
            }
            other => panic!("expected Conflict, got {other:?}"),
        }
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_FINISH), 0);
        let broken_chunks: Vec<DownloadChunkParams> =
            params_for(&requests, METHOD_FILES_DOWNLOAD_CHUNK);
        assert_eq!(broken_chunks.len(), 3);
        assert_eq!(broken_chunks[1].download_id, broken_chunks[2].download_id);
        let cancels: Vec<DownloadCancelParams> =
            params_for(&requests, METHOD_FILES_DOWNLOAD_CANCEL);
        assert_eq!(cancels.len(), 2);
        assert_eq!(cancels[1].download_id, broken_chunks[1].download_id);

        let bad_data = fs
            .download_bytes("bad-data.bin", None, |_, _| {})
            .resolve()
            .await
            .unwrap_err();
        match bad_data {
            FsError::Io(message) => assert!(message.contains("base64")),
            other => panic!("expected Io error, got {other:?}"),
        }
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 3);

        let finish_failed = fs
            .download_bytes("finish-fails.bin", None, |_, _| {})
            .resolve()
            .await
            .unwrap_err();
        assert!(
            matches!(finish_failed, FsError::Io(message) if message == "download finish failed")
        );
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_FINISH), 1);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 4);

        let missing = fs
            .download_bytes("missing.bin", None, |_, _| {})
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(missing, FsError::NotFound(path) if path == "missing.bin"));
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 4);
    }

    #[tokio::test]
    async fn resume_download_reports_progress_and_keeps_begin_metadata() {
        let (fs, requests, _server) = open_test_fs().await;

        let session = fs.begin_download("blob.bin").resolve().await.unwrap();
        assert_eq!(session.workspace_id, WORKSPACE_ID);
        assert_eq!(session.path, "blob.bin");
        assert_eq!(session.size, 12);
        assert_eq!(session.chunk_size, DOWNLOAD_CHUNK_SIZE);
        assert_eq!(session.etag, "download-etag");
        assert_eq!(session.mtime, 4000);
        let begin: DownloadBeginParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DOWNLOAD_BEGIN)).unwrap();
        assert_eq!(begin.workspace_id, WORKSPACE_ID);
        assert_eq!(begin.path, "blob.bin");

        let progress = Arc::new(Mutex::new(Vec::new()));
        let seen = progress.clone();
        let resumed = fs
            .resume_download(&session, b"01234", None, move |done, total| {
                seen.lock().unwrap().push((done, total))
            })
            .resolve()
            .await
            .unwrap();
        assert_eq!(resumed.path, "blob.bin");
        assert_eq!(resumed.bytes, DOWNLOAD_DATA_FOR_TEST);
        assert_eq!(resumed.etag, "download-etag");
        assert_eq!(resumed.mtime, 4000);
        assert_eq!(resumed.size, 12);
        assert_eq!(*progress.lock().unwrap(), vec![(5, 12), (10, 12), (12, 12)]);

        let status: DownloadStatusParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DOWNLOAD_STATUS)).unwrap();
        assert_eq!(status.download_id, session.download_id);
        let chunks: Vec<DownloadChunkParams> = params_for(&requests, METHOD_FILES_DOWNLOAD_CHUNK);
        assert_eq!(
            chunks.iter().map(|chunk| chunk.offset).collect::<Vec<_>>(),
            vec![5, 10]
        );
        assert_eq!(
            chunks.iter().map(|chunk| chunk.length).collect::<Vec<_>>(),
            vec![5, 2]
        );
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.download_id == session.download_id)
        );
        let finish: DownloadFinishParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DOWNLOAD_FINISH)).unwrap();
        assert_eq!(finish.download_id, session.download_id);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 0);

        let empty_progress = Arc::new(Mutex::new(Vec::new()));
        let seen_empty = empty_progress.clone();
        let empty_session = fs.begin_download("empty.bin").resolve().await.unwrap();
        let empty = fs
            .resume_download(&empty_session, b"", None, move |done, total| {
                seen_empty.lock().unwrap().push((done, total))
            })
            .resolve()
            .await
            .unwrap();
        assert!(empty.bytes.is_empty());
        assert_eq!(empty.size, 0);
        assert_eq!(empty.etag, "empty-etag");
        assert_eq!(empty.mtime, 4000);
        assert_eq!(*empty_progress.lock().unwrap(), vec![(0, 0)]);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CHUNK), 2);
    }

    #[tokio::test]
    async fn resume_download_pre_cancel_sends_nothing() {
        let (fs, requests, _server) = open_test_fs().await;
        let session = fs.begin_download("blob.bin").resolve().await.unwrap();
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_BEGIN), 1);

        let token = Cancellation::new();
        token.cancel();
        let progress = Arc::new(Mutex::new(Vec::new()));
        let seen = progress.clone();
        let cancelled = fs
            .resume_download(&session, b"01234", Some(token), move |done, total| {
                seen.lock().unwrap().push((done, total))
            })
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(cancelled, FsError::Io(message) if message == "transfer cancelled"));
        assert!(progress.lock().unwrap().is_empty());
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_STATUS), 0);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CHUNK), 0);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_FINISH), 0);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 0);
    }

    #[tokio::test]
    async fn resume_download_midflight_cancel_keeps_session_open() {
        let (fs, requests, _server) = open_test_fs().await;
        let session = fs
            .begin_download("slow-resume.bin")
            .resolve()
            .await
            .unwrap();

        let token = Cancellation::new();
        let cancel = token.clone();
        let progress = Arc::new(Mutex::new(Vec::new()));
        let seen = progress.clone();
        let cancelled = fs
            .resume_download(&session, b"01234", Some(token), move |done, total| {
                seen.lock().unwrap().push((done, total));
                if done == 10 {
                    cancel.cancel();
                }
            })
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(cancelled, FsError::Io(message) if message == "transfer cancelled"));
        assert_eq!(*progress.lock().unwrap(), vec![(5, 12), (10, 12)]);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_FINISH), 0);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 0);

        let resumed = fs
            .resume_download(&session, b"01234", None, |_, _| {})
            .resolve()
            .await
            .unwrap();
        assert_eq!(resumed.bytes, DOWNLOAD_DATA_FOR_TEST);
        assert_eq!(resumed.etag, session.etag);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_FINISH), 1);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 0);
    }

    #[tokio::test]
    async fn resume_download_error_keeps_session_open_for_retry() {
        let (fs, requests, _server) = open_test_fs().await;
        let session = fs
            .begin_download("resume-retry.bin")
            .resolve()
            .await
            .unwrap();
        assert_eq!(session.size, 12);

        let first = fs
            .resume_download(&session, b"01234", None, |_, _| {})
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(first, FsError::Io(message) if message == "transient chunk failure"));
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_FINISH), 0);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 0);

        let progress = Arc::new(Mutex::new(Vec::new()));
        let seen = progress.clone();
        let resumed = fs
            .resume_download(&session, b"01234", None, move |done, total| {
                seen.lock().unwrap().push((done, total))
            })
            .resolve()
            .await
            .unwrap();
        assert_eq!(resumed.bytes, DOWNLOAD_DATA_FOR_TEST);
        assert_eq!(resumed.etag, session.etag);
        assert_eq!(resumed.mtime, session.mtime);
        assert_eq!(*progress.lock().unwrap(), vec![(5, 12), (10, 12), (12, 12)]);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_FINISH), 1);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 0);
        let chunks: Vec<DownloadChunkParams> = params_for(&requests, METHOD_FILES_DOWNLOAD_CHUNK);
        assert!(chunks.len() >= 2);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.download_id == session.download_id)
        );

        let oversized_session = fs.begin_download("blob.bin").resolve().await.unwrap();
        let oversized = fs
            .resume_download(&oversized_session, b"0123456789abc", None, |_, _| {})
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(oversized, FsError::BadPath(path) if path == "blob.bin"));
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 0);
    }

    #[tokio::test]
    async fn download_cancel_releases_session() {
        let (fs, requests, _server) = open_test_fs().await;
        let session = fs.begin_download("blob.bin").resolve().await.unwrap();
        fs.download_cancel(&session.download_id)
            .resolve()
            .await
            .unwrap();
        let cancel: DownloadCancelParams =
            serde_json::from_value(last_params(&requests, METHOD_FILES_DOWNLOAD_CANCEL)).unwrap();
        assert_eq!(cancel.download_id, session.download_id);
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_FINISH), 0);

        let missing = fs
            .resume_download(&session, b"01234", None, |_, _| {})
            .resolve()
            .await
            .unwrap_err();
        assert!(matches!(missing, FsError::NotFound(path) if path.contains("download session")));
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_STATUS), 1);

        fs.download_cancel("unknown-download")
            .resolve()
            .await
            .unwrap();
        assert_eq!(method_count(&requests, METHOD_FILES_DOWNLOAD_CANCEL), 2);
    }

    const DOWNLOAD_DATA_FOR_TEST: &[u8] = b"0123456789ab";
}
