//! Workspace method dispatch and idempotent retries across connections.

use super::{Core, parse_params, to_value};
use crate::error::CoreError;
use crate::manager::terminal_ids;
use crate::search::CancelSignal;
use crate::{files, git, host, search};
use cob_server_protocol::{
    CloseWorkspaceParams, CloseWorkspaceResult, CreateFileParams, DeleteFileParams, ErrorCode,
    EventsSinceParams, FilePathParams as FilePathParamsAlias, FilesFindParams, FilesSearchParams,
    GitBranchDeleteParams, GitBranchParams, GitBranchesParams, GitCommitParams, GitDiffParams,
    GitDiscardParams, GitLogParams, GitPathsParams, GitPushParams, GitShowParams, GitStatusParams,
    HostDirResult, HostPathParams, ListFilesParams, ListWorkspacesResult, METHOD_AGENT_DISCOVER,
    METHOD_EVENTS_SINCE, METHOD_FILES_COPY, METHOD_FILES_CREATE, METHOD_FILES_DELETE,
    METHOD_FILES_DOWNLOAD_BEGIN, METHOD_FILES_DOWNLOAD_CANCEL, METHOD_FILES_DOWNLOAD_CHUNK,
    METHOD_FILES_DOWNLOAD_FINISH, METHOD_FILES_DOWNLOAD_STATUS, METHOD_FILES_FIND,
    METHOD_FILES_LIST, METHOD_FILES_READ, METHOD_FILES_READ_BYTES, METHOD_FILES_RENAME,
    METHOD_FILES_RESTORE_TRASH, METHOD_FILES_SEARCH, METHOD_FILES_STAT, METHOD_FILES_UPLOAD_BEGIN,
    METHOD_FILES_UPLOAD_CANCEL, METHOD_FILES_UPLOAD_CHUNK, METHOD_FILES_UPLOAD_FINISH,
    METHOD_FILES_UPLOAD_STATUS, METHOD_FILES_WRITE, METHOD_GIT_BRANCH_CREATE,
    METHOD_GIT_BRANCH_DELETE, METHOD_GIT_BRANCH_SWITCH, METHOD_GIT_BRANCHES,
    METHOD_GIT_CHERRY_PICK, METHOD_GIT_COMMIT, METHOD_GIT_DIFF, METHOD_GIT_DISCARD, METHOD_GIT_LOG,
    METHOD_GIT_MERGE, METHOD_GIT_PUSH, METHOD_GIT_REBASE, METHOD_GIT_SHOW, METHOD_GIT_STAGE,
    METHOD_GIT_STATUS, METHOD_GIT_UNSTAGE, METHOD_HOST_CANONICAL_DIR, METHOD_HOST_INFO,
    METHOD_HOST_LIST_DIRS, METHOD_TREE_ATTACH, METHOD_TREE_DETACH, METHOD_TREE_RETENTION,
    METHOD_TREE_UPDATE, METHOD_WORKSPACE_CLOSE, METHOD_WORKSPACE_LIST, METHOD_WORKSPACE_OPEN,
    OpenWorkspaceParams, ProtocolError, RestoreTrashParams, TransferFileParams, TreeAttach,
    TreeRetention, TreeUpdate, WorkspaceInfo, WriteFileParams,
};
use serde_json::Value;
use std::collections::VecDeque;

/// Number of completed idempotent mutation results retained for retries.
const IDEMPOTENCY_CACHE_LIMIT: usize = 256;
/// RPCs whose successful result can be replayed for a repeated idempotency key.
const IDEMPOTENT_FILE_METHODS: &[&str] = &[
    METHOD_FILES_WRITE,
    METHOD_FILES_CREATE,
    METHOD_FILES_RENAME,
    METHOD_FILES_COPY,
    METHOD_FILES_DELETE,
    METHOD_FILES_UPLOAD_BEGIN,
    METHOD_FILES_UPLOAD_CHUNK,
    METHOD_FILES_UPLOAD_FINISH,
];

#[derive(Default)]
pub(super) struct IdempotencyCache {
    entries: VecDeque<IdempotencyEntry>,
}

struct IdempotencyEntry {
    method: String,
    key: String,
    fingerprint: String,
    result: Value,
}

impl Core {
    /// Dispatch one domain RPC by its wire method name. Mutating file RPCs
    /// that carry an `idempotency_key` replay the cached successful result for
    /// a repeated key with identical parameters.
    pub fn call(&self, method: &str, params: &Value) -> Result<Value, ProtocolError> {
        self.call_with_cancel(method, params, None)
    }

    /// File walkers and read-only Git queries install a cancellation callback
    /// for the duration of their work. Other methods ignore the signal.
    pub fn call_cancellable(
        &self,
        method: &str,
        params: &Value,
        cancel: Option<&CancelSignal>,
    ) -> Result<Value, ProtocolError> {
        self.call_with_cancel(method, params, cancel)
    }

    fn call_with_cancel(
        &self,
        method: &str,
        params: &Value,
        cancel: Option<&CancelSignal>,
    ) -> Result<Value, ProtocolError> {
        if let Some(key) = idempotency_key(method, params)? {
            return self.call_idempotent(method, params, &key, cancel);
        }
        self.dispatch(method, params, cancel)
    }

    fn call_idempotent(
        &self,
        method: &str,
        params: &Value,
        key: &str,
        cancel: Option<&CancelSignal>,
    ) -> Result<Value, ProtocolError> {
        let fingerprint = request_fingerprint(params);
        // Serialize retries in each domain without blocking keyed file RPCs
        // behind a remote push. Cache entries are scoped by method and key.
        let domain = if Self::is_git_write(method) {
            &self.keyed_git
        } else {
            &self.keyed_files
        };
        let _guard = domain.lock().unwrap_or_else(|e| e.into_inner());
        let cache = self
            .idempotency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = cache
            .entries
            .iter()
            .find(|entry| entry.method == method && entry.key == key)
        {
            if entry.fingerprint != fingerprint {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidParams,
                    format!("idempotency key {key:?} was already used with different parameters"),
                ));
            }
            return Ok(entry.result.clone());
        }
        drop(cache);
        let result = self.dispatch(method, params, cancel)?;
        let mut cache = self.idempotency.lock().unwrap_or_else(|e| e.into_inner());
        cache.entries.push_back(IdempotencyEntry {
            method: method.to_string(),
            key: key.to_string(),
            fingerprint,
            result: result.clone(),
        });
        while cache.entries.len() > IDEMPOTENCY_CACHE_LIMIT {
            cache.entries.pop_front();
        }
        Ok(result)
    }

    fn dispatch(
        &self,
        method: &str,
        params: &Value,
        cancel: Option<&CancelSignal>,
    ) -> Result<Value, ProtocolError> {
        match method {
            METHOD_HOST_INFO => {
                let result = host::host_info(self.host_home.as_deref());
                to_value(&result)
            }
            METHOD_HOST_LIST_DIRS => {
                let params: HostPathParams = parse_params(params)?;
                let result = host::list_dirs(&params.path).map_err(ProtocolError::from)?;
                to_value(&result)
            }
            METHOD_HOST_CANONICAL_DIR => {
                let params: HostPathParams = parse_params(params)?;
                let result = host::canonical_dir(&params.path).map_err(ProtocolError::from)?;
                to_value(&HostDirResult { path: result })
            }
            METHOD_AGENT_DISCOVER => {
                let params: Option<cob_server_protocol::AgentDiscoveryParams> =
                    parse_params(params)?;
                let result = host::discover_agents(params.unwrap_or_default());
                to_value(&result)
            }
            cob_server_protocol::METHOD_CHAT => {
                let request: cob_server_protocol::ChatRequest = parse_params(params)?;
                let reply = self.with_workspace(&request.workspace_id, |workspace| {
                    workspace
                        .chats
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .exchange(&workspace.root, request.handle, request.action)
                })?;
                to_value(&reply)
            }
            METHOD_TREE_ATTACH => {
                let request: TreeAttach = parse_params(params)?;
                let manager = self.manager();
                if request.session_id != manager.session.session_id {
                    return Err(ProtocolError::new(ErrorCode::NotFound, "unknown session"));
                }
                to_value(&manager.snapshot())
            }
            METHOD_TREE_UPDATE => {
                let change: TreeUpdate = parse_params(params)?;
                to_value(
                    &self
                        .manager()
                        .update(change, &self.manager.default.terminals)?,
                )
            }
            cob_server_protocol::METHOD_TREE_RENAME => {
                let change: cob_server_protocol::TreeRename = parse_params(params)?;
                if change.name.trim().is_empty() {
                    return Err(CoreError::invalid_params("empty workspace name").into());
                }
                let mut manager = self.manager();
                let mut next = manager.session.clone();
                let row = next
                    .workspaces
                    .iter_mut()
                    .find(|r| r.id == change.workspace_id)
                    .ok_or_else(|| CoreError::workspace_not_found(&change.workspace_id))?;
                let name = change.name.trim();
                row.name = name.to_owned();
                manager.commit(next)?;
                if let Some(runtime) = self
                    .lock_inner()
                    .workspaces
                    .iter_mut()
                    .find(|w| w.id == change.workspace_id)
                {
                    runtime.name = name.to_owned();
                }
                to_value(&true)
            }
            cob_server_protocol::METHOD_TREE_DELETE => {
                let request: CloseWorkspaceParams = parse_params(params)?;
                let mut manager = self.manager();
                let mut next = manager.session.clone();
                let index = next
                    .workspaces
                    .iter()
                    .position(|ws| ws.id == request.workspace_id)
                    .ok_or_else(|| CoreError::workspace_not_found(&request.workspace_id))?;
                let removed = next.workspaces.remove(index);
                manager.commit(next)?;
                for id in terminal_ids(&removed) {
                    let _ = self.manager.default.terminals.close(id);
                }
                self.release_workspace(&request.workspace_id, false);
                to_value(&true)
            }
            METHOD_TREE_DETACH => {
                let request: CloseWorkspaceParams = parse_params(params)?;
                self.manager().detach(&request.workspace_id)?;
                to_value(&true)
            }
            METHOD_TREE_RETENTION => {
                let request: TreeRetention = parse_params(params)?;
                if request.idle_days == 0 {
                    return Err(CoreError::invalid_params("idle_days must be positive").into());
                }
                let mut manager = self.manager();
                let mut next = manager.session.clone();
                next.idle_days = request.idle_days;
                manager.commit(next)?;
                to_value(&true)
            }
            cob_server_protocol::METHOD_SERVICE_BIND
                if self.role == cob_server_protocol::RuntimeRole::Service =>
            {
                let binding: WorkspaceInfo = parse_params(params)?;
                to_value(&self.open_bound_workspace(&binding.root, Some(&binding.id))?)
            }
            METHOD_WORKSPACE_OPEN => {
                let params: OpenWorkspaceParams = parse_params(params)?;
                let info = self
                    .open_workspace(&params.root)
                    .map_err(ProtocolError::from)?;
                to_value(&info)
            }
            METHOD_WORKSPACE_LIST => {
                let result = ListWorkspacesResult {
                    workspaces: self.list_workspaces(),
                };
                to_value(&result)
            }
            METHOD_WORKSPACE_CLOSE => {
                let params: CloseWorkspaceParams = parse_params(params)?;
                let closed = self.close_workspace(&params.workspace_id);
                to_value(&CloseWorkspaceResult { closed })
            }
            METHOD_FILES_LIST => {
                let params: ListFilesParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    files::list(&workspace.id, &workspace.fs, params)
                })?;
                to_value(&result)
            }
            METHOD_FILES_STAT => {
                let params: FilePathParamsAlias = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    files::stat(&workspace.id, &workspace.fs, &params.path)
                })?;
                to_value(&result)
            }
            METHOD_FILES_READ => {
                let params: FilePathParamsAlias = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    files::read(&workspace.id, &workspace.fs, &params.path)
                })?;
                to_value(&result)
            }
            METHOD_FILES_READ_BYTES => {
                let params: FilePathParamsAlias = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    files::read_bytes(&workspace.id, &workspace.fs, &params.path)
                })?;
                to_value(&result)
            }
            METHOD_FILES_WRITE => {
                let params: WriteFileParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    let changed = [params.path.clone()];
                    let result = files::write(&workspace.id, &workspace.fs, params)?;
                    workspace.fs.invalidate_search(&changed);
                    workspace.state.invalidate_git_status();
                    Ok(result)
                })?;
                to_value(&result)
            }
            METHOD_FILES_CREATE => {
                let params: CreateFileParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    let changed = [params.path.clone()];
                    let result = files::create(&workspace.id, &workspace.fs, params)?;
                    workspace.fs.invalidate_search(&changed);
                    workspace.state.invalidate_git_status();
                    Ok(result)
                })?;
                to_value(&result)
            }
            METHOD_FILES_RENAME => {
                let params: TransferFileParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    let changed = [params.from.clone(), params.to.clone()];
                    let result = files::rename(&workspace.fs, params)?;
                    workspace.fs.invalidate_search(&changed);
                    workspace.state.invalidate_git_status();
                    Ok(result)
                })?;
                to_value(&result)
            }
            METHOD_FILES_COPY => {
                let params: TransferFileParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    let changed = [params.to.clone()];
                    let result = files::copy(&workspace.fs, params)?;
                    workspace.fs.invalidate_search(&changed);
                    workspace.state.invalidate_git_status();
                    Ok(result)
                })?;
                to_value(&result)
            }
            METHOD_FILES_DELETE => {
                let params: DeleteFileParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    let changed = [params.path.clone()];
                    let result = files::delete(&workspace.fs, params)?;
                    workspace.fs.invalidate_search(&changed);
                    workspace.state.invalidate_git_status();
                    Ok(result)
                })?;
                to_value(&result)
            }
            METHOD_FILES_RESTORE_TRASH => {
                let params: RestoreTrashParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    let changed = [params.path.clone()];
                    let result = files::restore_trash(&workspace.fs, params)?;
                    workspace.fs.invalidate_search(&changed);
                    workspace.state.invalidate_git_status();
                    Ok(result)
                })?;
                to_value(&result)
            }
            METHOD_FILES_SEARCH => {
                let params: FilesSearchParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    search::search(&workspace.id, &workspace.fs.search_index(), params, cancel)
                })?;
                to_value(&result)
            }
            METHOD_FILES_FIND => {
                let params: FilesFindParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    search::find(&workspace.id, &workspace.fs.search_index(), params, cancel)
                })?;
                to_value(&result)
            }
            METHOD_FILES_UPLOAD_BEGIN => self.upload_begin(parse_params(params)?),
            METHOD_FILES_UPLOAD_CHUNK => self.upload_chunk(params),
            METHOD_FILES_UPLOAD_STATUS => self.upload_status(params),
            METHOD_FILES_UPLOAD_FINISH => self.upload_finish(params),
            METHOD_FILES_UPLOAD_CANCEL => self.upload_cancel(params),
            METHOD_FILES_DOWNLOAD_BEGIN => self.download_begin(parse_params(params)?),
            METHOD_FILES_DOWNLOAD_CHUNK => self.download_chunk(params),
            METHOD_FILES_DOWNLOAD_STATUS => self.download_status(params),
            METHOD_FILES_DOWNLOAD_FINISH => self.download_finish(params),
            METHOD_FILES_DOWNLOAD_CANCEL => self.download_cancel(params),
            METHOD_GIT_STATUS => {
                let query = git::Query::new(cancel)?;
                let params: GitStatusParams = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    workspace.cached_git_status(&query)
                })?;
                query.check()?;
                to_value(&result)
            }
            METHOD_GIT_DIFF => {
                let query = git::Query::new(cancel)?;
                let params: GitDiffParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    query.diff(
                        &workspace.id,
                        &workspace.root,
                        workspace.state.generation(),
                        params,
                    )
                })?;
                query.check()?;
                to_value(&result)
            }
            METHOD_GIT_LOG => {
                let query = git::Query::new(cancel)?;
                let params: GitLogParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    query.log(
                        &workspace.id,
                        &workspace.root,
                        workspace.state.generation(),
                        params,
                    )
                })?;
                query.check()?;
                to_value(&result)
            }
            METHOD_GIT_SHOW => {
                let query = git::Query::new(cancel)?;
                let params: GitShowParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    query.show(
                        &workspace.id,
                        &workspace.root,
                        workspace.state.generation(),
                        params,
                    )
                })?;
                query.check()?;
                to_value(&result)
            }
            METHOD_GIT_BRANCHES => {
                let query = git::Query::new(cancel)?;
                let params: GitBranchesParams = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    query.branches(&workspace.id, &workspace.root, workspace.state.generation())
                })?;
                query.check()?;
                to_value(&result)
            }
            cob_server_protocol::METHOD_GIT_REPOSITORY => {
                let params: GitBranchesParams = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    git::repository(&workspace.root)
                })?;
                to_value(&result)
            }
            cob_server_protocol::METHOD_GIT_STASH_SHOW => {
                let params: GitShowParams = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    git::stash_show(
                        &workspace.id,
                        &workspace.root,
                        workspace.state.generation(),
                        &params.revision,
                    )
                })?;
                to_value(&result)
            }
            cob_server_protocol::METHOD_GIT_ACTION => {
                let params: cob_server_protocol::GitActionParams = parse_params(params)?;
                let result = self.with_git_write(&params.workspace_id, |workspace| {
                    let result = git::action(&workspace.root, params.action);
                    if result.is_err() {
                        // Stash application and pull can leave a changed working tree.
                        self.broadcast.publish(workspace.state.publish_git_change());
                    }
                    result
                })?;
                to_value(&result)
            }
            METHOD_GIT_STAGE => {
                let params: GitPathsParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::stage(&workspace.root, params)
                })?;
                to_value(&result)
            }
            METHOD_GIT_UNSTAGE => {
                let params: GitPathsParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::unstage(&workspace.root, params)
                })?;
                to_value(&result)
            }
            METHOD_GIT_DISCARD => {
                let params: GitDiscardParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::discard(&workspace.root, params)
                })?;
                to_value(&result)
            }
            METHOD_GIT_MERGE
            | METHOD_GIT_REBASE
            | METHOD_GIT_CHERRY_PICK
            | cob_server_protocol::METHOD_GIT_REVERT => {
                let params: cob_server_protocol::GitIntegrationParams = parse_params(params)?;
                let operation = match method {
                    METHOD_GIT_MERGE => "merge",
                    METHOD_GIT_REBASE => "rebase",
                    cob_server_protocol::METHOD_GIT_REVERT => "revert",
                    _ => "cherry-pick",
                };
                let result = self.with_git_write(&params.workspace_id, |workspace| {
                    let result = git::integrate(&workspace.root, operation, &params);
                    // A failed command can leave a changed index and a paused operation.
                    if matches!(&result, Err(error) if error.code == ErrorCode::Conflict) {
                        self.broadcast.publish(workspace.state.publish_git_change());
                    }
                    result
                })?;
                to_value(&result)
            }
            METHOD_GIT_COMMIT => {
                let params: GitCommitParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::commit(&workspace.id, &workspace.root, params)
                })?;
                to_value(&result)
            }
            cob_server_protocol::METHOD_GIT_PUSH_STATUS => {
                let request: GitPushParams = parse_params(params)?;
                let key = idempotency_key(METHOD_GIT_PUSH, params)?.ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::InvalidParams,
                        "push status requires idempotency_key",
                    )
                })?;
                to_value(&self.pushes.status(&request.workspace_id, &key)?)
            }
            METHOD_GIT_PUSH => {
                let params: GitPushParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    self.pushes.run(&workspace.root, params)
                })?;
                to_value(&result)
            }
            cob_server_protocol::METHOD_GIT_WORKTREE_CREATE => {
                let params: GitBranchParams = parse_params(params)?;
                let result = self.with_git_write(&params.workspace_id, |workspace| {
                    cob_git::GitRepo::new(&workspace.root)
                        .and_then(|repo| repo.create_worktree(&params.name))
                        .map_err(CoreError::from_git)?;
                    Ok(cob_server_protocol::OperationResult::ok())
                })?;
                to_value(&result)
            }
            METHOD_GIT_BRANCH_CREATE => {
                let params: GitBranchParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::branch_create(&workspace.root, params)
                })?;
                to_value(&result)
            }
            METHOD_GIT_BRANCH_SWITCH => {
                let params: GitBranchParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::branch_switch(&workspace.root, params)
                })?;
                to_value(&result)
            }
            METHOD_GIT_BRANCH_DELETE => {
                let params: GitBranchDeleteParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::branch_delete(&workspace.root, params)
                })?;
                to_value(&result)
            }
            METHOD_EVENTS_SINCE => {
                let params: EventsSinceParams = parse_params(params)?;
                let result =
                    self.events_since(&params.workspace_id, params.after_seq, &params.topics)?;
                to_value(&result)
            }
            other => Err(ProtocolError::new(
                ErrorCode::UnknownMethod,
                format!("unknown method: {other}"),
            )),
        }
    }
}

/// Extract a validated idempotency key from mutating file RPC parameters.
fn idempotency_key(method: &str, params: &Value) -> Result<Option<String>, ProtocolError> {
    if !IDEMPOTENT_FILE_METHODS.contains(&method) && !Core::is_git_write(method) {
        return Ok(None);
    }
    let Some(value) = params.get("idempotency_key") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(key) = value.as_str() else {
        return Err(ProtocolError::new(
            ErrorCode::InvalidParams,
            "idempotency_key must be a string",
        ));
    };
    if key.is_empty() || key.len() > 200 || key.chars().any(char::is_control) {
        return Err(ProtocolError::new(
            ErrorCode::InvalidParams,
            "idempotency_key must be 1-200 bytes without control characters",
        ));
    }
    Ok(Some(key.to_string()))
}

fn request_fingerprint(params: &Value) -> String {
    use sha1::{Digest, Sha1};

    let mut value = params.clone();
    if let Some(object) = value.as_object_mut() {
        object.remove("idempotency_key");
    }
    let serialized = serde_json::to_vec(&value).unwrap_or_default();
    let digest = Sha1::digest(&serialized);
    let mut fingerprint = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(fingerprint, "{byte:02x}");
    }
    fingerprint
}
