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
mod tests;
