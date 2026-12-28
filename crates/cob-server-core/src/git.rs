//! Git queries run on the workspace host.
//!
//! Repository discovery, working-tree status, diff, log and branch queries are
//! computed with `gix`. When `gix` cannot answer (unsupported repository
//! layout, unusual configuration), the same unified result model falls back to
//! the system `git` driver in `cob-git`; callers always see one model
//! regardless of the driver.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use cob_git::{CommitOptions, FileDiff, GitError, GitOperation, GitRepo, GitStatus};
use cob_server_protocol::{
    ErrorCode, GitBranchDeleteParams, GitBranchEntry, GitBranchParams, GitBranchesResult,
    GitCommitEntry, GitCommitParams, GitCommitResult, GitDiffParams, GitDiffResult,
    GitDiscardParams, GitFileEntry, GitLogParams, GitLogResult, GitPathsParams, GitPushParams,
    GitShowParams, GitShowResult, GitStatusResult, MAX_PATCH_BYTES, OperationResult,
};
use gix::bstr::{BStr, ByteSlice};

use crate::error::{CoreError, is_not_repository_message};

use crate::search::CancelSignal;
mod review;
pub use review::{action, repository, stash_show};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
pub(crate) struct Query<'a> {
    signal: Option<&'a CancelSignal>,
    interrupted: Arc<AtomicBool>,
    #[cfg(test)]
    checkpoint: Option<Box<dyn Fn() + Send>>,
}

impl<'a> Query<'a> {
    pub(crate) fn new(signal: Option<&'a CancelSignal>) -> Result<Self, CoreError> {
        let query = Self {
            signal,
            interrupted: Arc::default(),
            #[cfg(test)]
            checkpoint: None,
        };
        if let Some(signal) = signal {
            let mut slot = signal.lock().unwrap_or_else(|e| e.into_inner());
            if slot.0 {
                return Err(CoreError::new(ErrorCode::Cancelled, "Git query cancelled"));
            }
            let flag = query.interrupted.clone();
            slot.1 = Some(Box::new(move || flag.store(true, Ordering::Relaxed)));
        }
        Ok(query)
    }

    pub(crate) fn check(&self) -> Result<(), CoreError> {
        if self.interrupted.load(Ordering::Relaxed) {
            return Err(CoreError::new(ErrorCode::Cancelled, "Git query cancelled"));
        }
        Ok(())
    }
}

impl Drop for Query<'_> {
    fn drop(&mut self) {
        if let Some(signal) = self.signal {
            signal.lock().unwrap_or_else(|e| e.into_inner()).1 = None;
        }
    }
}

pub fn status(
    workspace_id: &str,
    root: &Path,
    generation: u64,
) -> Result<GitStatusResult, CoreError> {
    Query::default().status(workspace_id, root, generation)
}
impl Query<'_> {
    pub(crate) fn status(
        &self,
        workspace_id: &str,
        root: &Path,
        generation: u64,
    ) -> Result<GitStatusResult, CoreError> {
        self.check()?;
        let error = match gix_status(self, workspace_id, root, generation) {
            Ok(Some(result)) => return Ok(result),
            Ok(None) => return Ok(not_a_repository(workspace_id, root, generation)),
            Err(error) => error,
        };
        self.check()?;
        log::debug!(
            "gix status failed for {}: {error}; falling back to system git",
            root.display()
        );
        status_with_git(self, workspace_id, root, generation)
    }
}

pub fn diff(
    workspace_id: &str,
    root: &Path,
    generation: u64,
    params: GitDiffParams,
) -> Result<GitDiffResult, CoreError> {
    Query::default().diff(workspace_id, root, generation, params)
}
impl Query<'_> {
    pub(crate) fn diff(
        &self,
        workspace_id: &str,
        root: &Path,
        generation: u64,
        params: GitDiffParams,
    ) -> Result<GitDiffResult, CoreError> {
        self.check()?;
        if params.path.is_empty() {
            return Err(CoreError::invalid_params("diff path is empty"));
        }
        let error = match gix_diff(self, workspace_id, root, generation, &params) {
            Ok(Some(result)) => return Ok(result),
            Ok(None) => return Err(not_a_repository_error(root)),
            Err(error) if error.code == ErrorCode::InvalidParams => return Err(error),
            Err(error) => error,
        };
        self.check()?;
        log::debug!(
            "gix diff failed for {}: {error}; falling back to system git",
            root.display()
        );
        diff_with_git(self, workspace_id, root, generation, params)
    }
}

fn diff_with_git(
    query: &Query<'_>,
    workspace_id: &str,
    root: &Path,
    generation: u64,
    params: GitDiffParams,
) -> Result<GitDiffResult, CoreError> {
    query.check()?;
    let repo = open_repo(root)?;
    query.check()?;
    let file_diff = repo
        .file_diff(&params.path, params.orig_path.as_deref(), params.staged)
        .map_err(CoreError::from_git)?;
    query.check()?;
    let text = cob_git::unified_patch(&file_diff).unwrap_or_default();
    Ok(GitDiffResult {
        context: diff_context(&file_diff, &text),
        review_id: file_diff.review_id,
        workspace_id: workspace_id.to_string(),
        generation,
        path: params.path,
        staged: params.staged,
        text,
        binary: file_diff.binary,
        truncated: file_diff.truncated,
    })
}

fn diff_context(diff: &FileDiff, compact: &str) -> Option<cob_server_protocol::GitDiffContext> {
    let full = cob_git::full_context_patch(diff)?;
    let patch = (full != compact).then_some(full);
    // Leave space for the RPC envelope and paths. Unusually large escaped
    // patches still get the original compact result.
    if let Some(full) = &patch
        && full.len() + compact.len() > cob_server_protocol::MAX_FRAME_BYTES / 7
        && serde_json::to_vec(&(full, compact)).ok()?.len()
            > cob_server_protocol::MAX_FRAME_BYTES - 65536
    {
        return None;
    }
    Some(cob_server_protocol::GitDiffContext {
        patch,
        old_final_lf: diff.old_ends_with_newline,
        new_final_lf: diff.new_ends_with_newline,
    })
}

pub fn log(
    workspace_id: &str,
    root: &Path,
    generation: u64,
    params: GitLogParams,
) -> Result<GitLogResult, CoreError> {
    Query::default().log(workspace_id, root, generation, params)
}
impl Query<'_> {
    pub(crate) fn log(
        &self,
        workspace_id: &str,
        root: &Path,
        generation: u64,
        params: GitLogParams,
    ) -> Result<GitLogResult, CoreError> {
        self.check()?;
        if params.limit == 0 {
            return Err(CoreError::invalid_params("log limit must be at least 1"));
        }
        let error = match gix_log(self, workspace_id, root, generation, &params) {
            Ok(Some(result)) => return Ok(result),
            Ok(None) => return Err(not_a_repository_error(root)),
            Err(error) if error.code == ErrorCode::InvalidParams => return Err(error),
            Err(error) => error,
        };
        self.check()?;
        log::debug!(
            "gix log failed for {}: {error}; falling back to system git",
            root.display()
        );
        log_with_git(self, workspace_id, root, generation, params)
    }
}

fn log_with_git(
    query: &Query<'_>,
    workspace_id: &str,
    root: &Path,
    generation: u64,
    params: GitLogParams,
) -> Result<GitLogResult, CoreError> {
    query.check()?;
    let repo = open_repo(root)?;
    query.check()?;
    let commits = repo
        .log_page(params.limit as usize, params.offset)
        .map_err(CoreError::from_git)?
        .into_iter()
        .map(|commit| GitCommitEntry {
            hash: commit.hash,
            author: commit.author,
            date: commit.date,
            subject: commit.subject,
        })
        .collect();
    Ok(GitLogResult {
        workspace_id: workspace_id.to_string(),
        generation,
        commits,
    })
}

impl Query<'_> {
    pub(crate) fn show(
        &self,
        workspace_id: &str,
        root: &Path,
        generation: u64,
        params: GitShowParams,
    ) -> Result<GitShowResult, CoreError> {
        self.check()?;
        let mut result = self.show_native(workspace_id, root, generation, params)?;
        self.check()?;
        (result.patch, result.truncated) = truncate_patch(result.patch);
        Ok(result)
    }
}

/// Local views share commit lookup and metadata without imposing the wire size cap.
pub fn show_native(
    workspace_id: &str,
    root: &Path,
    generation: u64,
    params: GitShowParams,
) -> Result<GitShowResult, CoreError> {
    Query::default().show_native(workspace_id, root, generation, params)
}
impl Query<'_> {
    pub(crate) fn show_native(
        &self,
        workspace_id: &str,
        root: &Path,
        generation: u64,
        params: GitShowParams,
    ) -> Result<GitShowResult, CoreError> {
        self.check()?;
        let revision = params.revision.trim();
        if revision.is_empty() {
            return Err(CoreError::invalid_params("revision is empty"));
        }
        let repo = open_repo(root)?;
        self.check()?;
        let detail = repo.commit_detail(revision).map_err(CoreError::from_git)?;
        Ok(GitShowResult {
            workspace_id: workspace_id.to_string(),
            generation,
            hash: detail.hash,
            author: detail.author,
            date: detail.date,
            message: detail.message,
            patch: detail.patch,
            truncated: false,
        })
    }
}

fn truncate_patch(patch: String) -> (String, bool) {
    if patch.len() <= MAX_PATCH_BYTES {
        return (patch, false);
    }
    let mut end = MAX_PATCH_BYTES;
    while end > 0 && !patch.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = patch;
    truncated.truncate(end);
    (truncated, true)
}

impl Query<'_> {
    pub(crate) fn branches(
        &self,
        workspace_id: &str,
        root: &Path,
        generation: u64,
    ) -> Result<GitBranchesResult, CoreError> {
        self.check()?;
        let error = match gix_branches(self, workspace_id, root, generation) {
            Ok(Some(result)) => return Ok(result),
            Ok(None) => return Err(not_a_repository_error(root)),
            Err(error) => error,
        };
        self.check()?;
        log::debug!(
            "gix branches failed for {}: {error}; falling back to system git",
            root.display()
        );
        branches_with_git(self, workspace_id, root, generation)
    }
}

fn branches_with_git(
    query: &Query<'_>,
    workspace_id: &str,
    root: &Path,
    generation: u64,
) -> Result<GitBranchesResult, CoreError> {
    query.check()?;
    let repo = open_repo(root)?;
    query.check()?;
    let branches = repo
        .branches_detailed()
        .map_err(CoreError::from_git)?
        .into_iter()
        .map(|branch| GitBranchEntry {
            name: branch.name,
            current: branch.current,
            upstream: branch.upstream,
            ahead: branch.ahead,
            behind: branch.behind,
        })
        .collect();
    Ok(GitBranchesResult {
        workspace_id: workspace_id.to_string(),
        generation,
        branches,
    })
}

pub fn stage(root: &Path, params: GitPathsParams) -> Result<OperationResult, CoreError> {
    validate_paths(&params.paths)?;
    let repo = open_repo(root)?;
    if params.all {
        repo.stage_all().map_err(CoreError::from_git)?;
    } else {
        repo.stage(&params.paths).map_err(CoreError::from_git)?;
    }
    Ok(OperationResult::ok())
}

pub fn unstage(root: &Path, params: GitPathsParams) -> Result<OperationResult, CoreError> {
    validate_paths(&params.paths)?;
    let repo = open_repo(root)?;
    if params.all {
        repo.unstage_all().map_err(CoreError::from_git)?;
    } else {
        repo.unstage(&params.paths).map_err(CoreError::from_git)?;
    }
    Ok(OperationResult::ok())
}

pub fn discard(root: &Path, params: GitDiscardParams) -> Result<OperationResult, CoreError> {
    validate_paths(&params.paths)?;
    if params.paths.is_empty() {
        return Ok(OperationResult::ok());
    }
    let repo = open_repo(root)?;
    if params.staged {
        repo.discard_staged(&params.paths)
            .map_err(CoreError::from_git)?;
    } else {
        repo.discard(&params.paths).map_err(CoreError::from_git)?;
    }
    Ok(OperationResult::ok())
}

pub fn commit(
    workspace_id: &str,
    root: &Path,
    params: GitCommitParams,
) -> Result<GitCommitResult, CoreError> {
    if params.message.trim().is_empty() && !params.amend {
        return Err(CoreError::invalid_params("commit message is empty"));
    }
    if params.message.chars().count() > 10_000 {
        return Err(CoreError::invalid_params("commit message is too long"));
    }
    let repo = open_repo(root)?;
    repo.commit_with(
        &params.message,
        CommitOptions {
            amend: params.amend,
            sign_off: params.sign_off,
            all: params.all,
            no_verify: params.no_verify,
            allow_empty: params.allow_empty,
        },
    )
    .map_err(CoreError::from_git)?;
    let hash = repo.head_hash().map_err(CoreError::from_git)?;
    Ok(GitCommitResult {
        workspace_id: workspace_id.to_string(),
        hash,
    })
}

pub fn integrate(
    root: &Path,
    op: &str,
    params: &cob_server_protocol::GitIntegrationParams,
) -> Result<OperationResult, CoreError> {
    use cob_server_protocol::{ErrorCode, GitIntegrationAction as Action};
    use std::process::{Command, Stdio};
    if !matches!(op, "merge" | "rebase" | "cherry-pick" | "revert") {
        return Err(CoreError::invalid_params("unknown git operation"));
    }
    let repo = open_repo(root)?;
    let active = repo.operation().label();
    let command = || {
        let mut cmd = Command::new("git");
        cmd.current_dir(repo.root())
            .env("GIT_EDITOR", ":")
            .env("GIT_SEQUENCE_EDITOR", ":")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    };
    let failed = |_| CoreError::new(ErrorCode::Internal, "cannot execute git");
    let mut cmd = command();
    cmd.arg(op);
    match (&params.action, params.target.as_deref()) {
        (Action::Start, Some(target)) => {
            if !active.is_empty() {
                return Err(CoreError::new(
                    ErrorCode::Conflict,
                    "git operation already in progress",
                ));
            }
            if target.is_empty() || target.starts_with('-') || target.chars().any(char::is_control)
            {
                return Err(CoreError::invalid_params("invalid git target"));
            }
            // Pass only a single verified commit to the mutating command.
            let resolved = command()
                .args([
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{target}^{{commit}}"),
                ])
                .stdout(Stdio::piped())
                .output()
                .map_err(failed)?;
            let hash = std::str::from_utf8(&resolved.stdout)
                .unwrap_or_default()
                .trim();
            if !resolved.status.success()
                || !matches!(hash.len(), 40 | 64)
                || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(CoreError::invalid_params("expected one git commit"));
            }
            if op == "merge" {
                cmd.arg("--no-edit");
            }
            cmd.arg(hash);
        }
        (Action::Continue | Action::Abort, None) => {
            if active != op {
                return Err(CoreError::new(
                    ErrorCode::Conflict,
                    "git operation does not match",
                ));
            }
            cmd.arg(if params.action == Action::Continue {
                "--continue"
            } else {
                "--abort"
            });
        }
        _ => return Err(CoreError::invalid_params("target required only for start")),
    }
    if !cmd.status().map_err(failed)?.success() {
        return Err(CoreError::new(
            ErrorCode::Conflict,
            if repo.operation().label() == op {
                "git operation paused; inspect git.status before continuing or aborting"
            } else {
                "git operation failed; check working tree and hooks"
            },
        ));
    }
    Ok(OperationResult::ok())
}

pub fn push(root: &Path, _params: GitPushParams) -> Result<OperationResult, CoreError> {
    let repo = open_repo(root)?;
    repo.push().map_err(CoreError::from_git)?;
    Ok(OperationResult::ok())
}

pub fn branch_create(
    root: &Path,
    params: GitBranchParams,
) -> Result<OperationResult, CoreError> {
    let repo = open_repo(root)?;
    repo.create_branch(&params.name)
        .map_err(CoreError::from_git)?;
    Ok(OperationResult::ok())
}

pub fn branch_switch(
    root: &Path,
    params: GitBranchParams,
) -> Result<OperationResult, CoreError> {
    let repo = open_repo(root)?;
    repo.switch_branch(&params.name)
        .map_err(CoreError::from_git)?;
    Ok(OperationResult::ok())
}

pub fn branch_delete(
    root: &Path,
    params: GitBranchDeleteParams,
) -> Result<OperationResult, CoreError> {
    let repo = open_repo(root)?;
    repo.delete_branch(&params.name, params.force)
        .map_err(CoreError::from_git)?;
    Ok(OperationResult::ok())
}

fn validate_paths(paths: &[String]) -> Result<(), CoreError> {
    if paths.iter().any(|path| path.is_empty()) {
        return Err(CoreError::invalid_params("git path is empty"));
    }
    Ok(())
}

fn open_repo(root: &Path) -> Result<GitRepo, CoreError> {
    GitRepo::new(root).map_err(|error| {
        if is_not_repository_message(error.message()) {
            CoreError::new(
                cob_server_protocol::ErrorCode::NotARepository,
                format!("workspace is not a git repository: {}", root.display()),
            )
        } else {
            CoreError::from_git(error)
        }
    })
}

fn status_with_git(
    query: &Query<'_>,
    workspace_id: &str,
    root: &Path,
    generation: u64,
) -> Result<GitStatusResult, CoreError> {
    query.check()?;
    let repo = match GitRepo::new(root) {
        Ok(repo) => repo,
        Err(error) if is_not_repository_message(error.message()) => {
            return Ok(not_a_repository(workspace_id, root, generation));
        }
        Err(error) => return Err(CoreError::from_git(error)),
    };
    query.check()?;
    let status = repo.status().map_err(CoreError::from_git)?;
    Ok(status_from_git(workspace_id, generation, status))
}

fn status_from_git(workspace_id: &str, generation: u64, status: GitStatus) -> GitStatusResult {
    GitStatusResult {
        workspace_id: workspace_id.to_string(),
        generation,
        is_repo: status.is_repo,
        root: status.root.to_string_lossy().into_owned(),
        branch: status.branch,
        upstream: status.upstream,
        ahead: status.ahead,
        behind: status.behind,
        operation: status.operation.label().to_string(),
        files: status
            .files
            .into_iter()
            .map(|file| GitFileEntry {
                path: file.path,
                orig_path: file.orig_path,
                index: file.index,
                worktree: file.worktree,
                staged: file.staged,
                unstaged: file.unstaged,
                kind: file.kind,
                label: file.label,
            })
            .collect(),
        ignored: status.ignored,
        error: status.error,
    }
}

fn not_a_repository(workspace_id: &str, root: &Path, generation: u64) -> GitStatusResult {
    GitStatusResult {
        workspace_id: workspace_id.to_string(),
        generation,
        is_repo: false,
        root: root.to_string_lossy().into_owned(),
        branch: String::new(),
        upstream: None,
        ahead: 0,
        behind: 0,
        operation: String::new(),
        files: Vec::new(),
        ignored: Vec::new(),
        error: None,
    }
}

/// Working-tree status through `gix`.
///
/// `Ok(None)` means the workspace is not inside a Git work tree. `Err` means
/// `gix` failed on a repository and the caller should fall back to system Git.
fn gix_status(
    query: &Query<'_>,
    workspace_id: &str,
    root: &Path,
    generation: u64,
) -> Result<Option<GitStatusResult>, CoreError> {
    query.check()?;
    let Some(repo) = discover_gix_repo(root)? else {
        return Ok(None);
    };
    let workdir = repo
        .workdir()
        .expect("discover_gix_repo rejects repositories without a work tree");
    let workdir = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());
    let root_canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let prefix = prefix_for(&root_canonical, &workdir);

    let head_name = repo.head_name().map_err(gix_error)?;
    let branch = head_name
        .as_ref()
        .map(|name| String::from_utf8_lossy(name.shorten().as_ref()).into_owned())
        .unwrap_or_else(|| "(detached)".to_string());

    let mut upstream = None;
    let mut ahead = 0u32;
    let mut behind = 0u32;
    if let Some(name) = head_name.as_ref()
        && let Ok(head_ref) = repo.find_reference(name.as_ref())
        && let Some(tracking) = head_ref.remote_tracking_ref_name(gix::remote::Direction::Fetch)
        && let Ok(tracking) = tracking
    {
        upstream = Some(String::from_utf8_lossy(tracking.shorten().as_ref()).into_owned());
        if let Ok(local_id) = repo.head_id()
            && let Ok(tracking_id) = repo.rev_parse_single(tracking.as_ref())
        {
            ahead =
                count_commits(query, &repo, local_id.detach(), tracking_id.detach()).unwrap_or(0);
            query.check()?;
            behind =
                count_commits(query, &repo, tracking_id.detach(), local_id.detach()).unwrap_or(0);
        }
    }

    query.check()?;
    let mut platform = repo.status(gix::progress::Discard).map_err(gix_error)?;
    platform = platform
        .should_interrupt_owned(query.interrupted.clone())
        .untracked_files(gix::status::UntrackedFiles::Files);
    platform.dirwalk_options_mut(|options| {
        options.set_emit_ignored(Some(gix::dir::walk::EmissionMode::CollapseDirectory));
    });
    let iter = platform
        .into_iter(None::<gix::bstr::BString>)
        .map_err(gix_error)?;

    let mut entries: BTreeMap<String, StatusEntry> = BTreeMap::new();
    let mut ignored = Vec::new();
    for item in iter {
        query.check()?;
        let item = item.map_err(gix_error)?;
        match item {
            gix::status::Item::TreeIndex(change) => match change {
                gix::diff::index::ChangeRef::Addition { location, .. } => {
                    if let Some(path) = workspace_path(location.as_ref(), &prefix) {
                        entries.entry(path).or_default().index = 'A';
                    }
                }
                gix::diff::index::ChangeRef::Deletion { location, .. } => {
                    if let Some(path) = workspace_path(location.as_ref(), &prefix) {
                        entries.entry(path).or_default().index = 'D';
                    }
                }
                gix::diff::index::ChangeRef::Modification { location, .. } => {
                    if let Some(path) = workspace_path(location.as_ref(), &prefix) {
                        entries.entry(path).or_default().index = 'M';
                    }
                }
                gix::diff::index::ChangeRef::Rewrite {
                    location,
                    source_location,
                    copy,
                    ..
                } => {
                    if let Some(path) = workspace_path(location.as_ref(), &prefix) {
                        let entry = entries.entry(path).or_default();
                        entry.index = if copy { 'C' } else { 'R' };
                        entry.orig_path = workspace_path(source_location.as_ref(), &prefix);
                    }
                }
            },
            gix::status::Item::IndexWorktree(item) => {
                let summary = item.summary();
                let source_path = match &item {
                    gix::status::index_worktree::Item::Rewrite { source, .. } => {
                        workspace_path(source.rela_path(), &prefix)
                    }
                    _ => None,
                };
                if let gix::status::index_worktree::Item::DirectoryContents { entry, .. } = &item
                    && matches!(entry.status, gix::dir::entry::Status::Ignored(_))
                {
                    if let Some(mut path) = workspace_path(entry.rela_path.as_bstr(), &prefix) {
                        if entry.disk_kind == Some(gix::dir::entry::Kind::Directory) {
                            path.push('/');
                        }
                        ignored.push(path);
                    }
                    continue;
                }
                let Some(summary) = summary else {
                    continue;
                };
                let Some(path) = workspace_path(item.rela_path(), &prefix) else {
                    continue;
                };
                let entry = entries.entry(path).or_default();
                match summary {
                    gix::status::index_worktree::iter::Summary::Added => {
                        entry.untracked = true;
                    }
                    gix::status::index_worktree::iter::Summary::Removed => {
                        entry.worktree = 'D';
                    }
                    gix::status::index_worktree::iter::Summary::Modified => {
                        entry.worktree = 'M';
                    }
                    gix::status::index_worktree::iter::Summary::TypeChange => {
                        entry.worktree = 'T';
                    }
                    gix::status::index_worktree::iter::Summary::Renamed => {
                        entry.worktree = 'R';
                        entry.orig_path = source_path;
                    }
                    gix::status::index_worktree::iter::Summary::Copied => {
                        entry.worktree = 'C';
                        entry.orig_path = source_path;
                    }
                    gix::status::index_worktree::iter::Summary::Conflict => {
                        entry.conflict = true;
                    }
                    gix::status::index_worktree::iter::Summary::IntentToAdd => {
                        entry.intent_to_add = true;
                    }
                }
            }
        }
    }

    let mut files = Vec::new();
    let mut untracked_files = Vec::new();
    for (path, entry) in entries {
        query.check()?;
        if entry.untracked {
            if let Some(file) = entry.into_file(path) {
                untracked_files.push(file);
            }
        } else if let Some(file) = entry.into_file(path) {
            files.push(file);
        }
    }
    // `git status --porcelain=v2` lists tracked changes first and untracked
    // entries afterwards, each group sorted by path. The `BTreeMap` iteration
    // above already supplies the path order within both groups.
    files.extend(untracked_files);
    ignored.sort();

    Ok(Some(GitStatusResult {
        workspace_id: workspace_id.to_string(),
        generation,
        is_repo: true,
        root: root.to_string_lossy().into_owned(),
        branch,
        upstream,
        ahead,
        behind,
        operation: gix_operation(&repo).to_string(),
        files,
        ignored,
        error: None,
    }))
}

const GIX_FILE_LIMIT: usize = 2 * 1024 * 1024;
const GIX_LOG_LIMIT: usize = 100;

enum GixSide {
    Missing,
    TooLarge,
    Data(Vec<u8>),
}

/// Discover a non-bare repository for the query paths. `Ok(None)` means the
/// workspace is not inside a Git work tree.
fn discover_gix_repo(root: &Path) -> Result<Option<gix::Repository>, CoreError> {
    let repo = match gix::discover(root) {
        Ok(repo) => repo,
        Err(error) if is_not_repository_message(&error.to_string()) => {
            // A `.git` entry at the workspace root is a repository marker, not
            // ordinary content. Let the system Git fallback decide whether a
            // malformed marker is an error or an enclosing repository.
            if root.join(".git").symlink_metadata().is_ok() {
                return Err(gix_error(error));
            }
            return Ok(None);
        }
        Err(error) => return Err(gix_error(error)),
    };
    let Some(workdir) = repo.workdir() else {
        return Ok(None);
    };
    let workdir = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());
    let root_canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if !same_path(&root_canonical, &workdir) {
        // `gix::discover` can skip a `.git` marker it cannot open and continue
        // upward, while Git either stops with an error or treats the enclosing
        // repository as the only candidate. Defer whenever a marker was
        // skipped between the workspace and the discovered work tree.
        let mut current = Some(root_canonical.as_path());
        while let Some(directory) = current {
            if same_path(directory, &workdir) {
                break;
            }
            if directory.join(".git").symlink_metadata().is_ok() {
                return Err(gix_error(format!(
                    "repository marker at {} was not recognized",
                    directory.display()
                )));
            }
            current = directory.parent();
        }
    }
    Ok(Some(repo))
}

fn same_path(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    #[cfg(windows)]
    {
        left.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&right.as_os_str().to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn not_a_repository_error(root: &Path) -> CoreError {
    CoreError::new(
        ErrorCode::NotARepository,
        format!("workspace is not a git repository: {}", root.display()),
    )
}

/// Whole-file diff through `gix`.
///
/// Staged changes compare HEAD against the index; unstaged changes compare the
/// index against the working tree. The patch text and binary/truncation flags
/// still come from the shared `cob-git` diff model so every driver produces the
/// same unified text.
fn gix_diff(
    query: &Query<'_>,
    workspace_id: &str,
    root: &Path,
    generation: u64,
    params: &GitDiffParams,
) -> Result<Option<GitDiffResult>, CoreError> {
    query.check()?;
    let Some(repo) = discover_gix_repo(root)? else {
        return Ok(None);
    };
    let workdir = repo
        .workdir()
        .expect("discover_gix_repo rejects repositories without a work tree")
        .to_path_buf();
    let workdir = std::fs::canonicalize(&workdir).unwrap_or(workdir);
    let root_canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let prefix = prefix_for(&root_canonical, &workdir);

    let old_path_text = params.orig_path.as_deref().unwrap_or(&params.path);
    let raw_path = cob_git::decode_status_path(&params.path);
    let raw_old_path = cob_git::decode_status_path(old_path_text);
    check_gix_path(&raw_path)?;
    check_gix_path(&raw_old_path)?;
    let full_path = repo_relative(&raw_path, &prefix);
    let full_old_path = repo_relative(&raw_old_path, &prefix);

    query.check()?;
    let old = if params.staged {
        gix_blob_at_head(&repo, &full_old_path)?
    } else {
        gix_blob_at_index(&repo, &full_old_path)?
    };
    query.check()?;
    let new = if params.staged {
        gix_blob_at_index(&repo, &full_path)?
    } else {
        gix_worktree_file(&root_canonical, &raw_path)?
    };
    query.check()?;
    let truncated = matches!(old, GixSide::TooLarge) || matches!(new, GixSide::TooLarge);
    let old_bytes = match old {
        GixSide::Data(bytes) => Some(bytes),
        GixSide::Missing | GixSide::TooLarge => None,
    };
    let new_bytes = match new {
        GixSide::Data(bytes) => Some(bytes),
        GixSide::Missing | GixSide::TooLarge => None,
    };
    query.check()?;
    let file_diff = FileDiff::build(
        &params.path,
        old_path_text,
        params.staged,
        old_bytes.as_deref(),
        new_bytes.as_deref(),
        truncated,
    );
    query.check()?;
    let text = cob_git::unified_patch(&file_diff).unwrap_or_default();
    Ok(Some(GitDiffResult {
        context: diff_context(&file_diff, &text),
        review_id: file_diff.review_id,
        workspace_id: workspace_id.to_string(),
        generation,
        path: params.path.clone(),
        staged: params.staged,
        text,
        binary: file_diff.binary,
        truncated: file_diff.truncated,
    }))
}

fn repo_relative(path: &[u8], prefix: &str) -> Vec<u8> {
    let mut full = Vec::with_capacity(prefix.len() + path.len());
    full.extend_from_slice(prefix.as_bytes());
    full.extend_from_slice(path);
    full
}

/// Validate a workspace-relative path with the same rules as `cob-gitcmd`.
fn check_gix_path(path: &[u8]) -> Result<(), CoreError> {
    let has_parent = |separators: &[u8]| {
        path.split(|byte| separators.contains(byte))
            .any(|part| part == b"..")
    };
    let has_control = match std::str::from_utf8(path) {
        Ok(text) => text.chars().any(char::is_control),
        Err(_) => path.iter().any(|byte| *byte < 0x20 || *byte == 0x7f),
    };
    let unsafe_path = path.is_empty()
        || path.starts_with(b"-")
        || path.starts_with(b"/")
        || has_control
        || if cfg!(windows) {
            path.starts_with(b"\\") || path.contains(&b':') || has_parent(b"/\\")
        } else {
            has_parent(b"/")
        };
    if unsafe_path {
        return Err(CoreError::new(
            ErrorCode::InvalidParams,
            format!("unsafe git path: {}", String::from_utf8_lossy(path)),
        ));
    }
    Ok(())
}

fn gix_path_components(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.split(|byte| *byte == b'/')
        .filter(|part| !part.is_empty())
}

fn gix_os_path(bytes: &[u8]) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        std::path::PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn read_gix_blob(repo: &gix::Repository, id: gix::ObjectId) -> Result<GixSide, CoreError> {
    let mut blob = repo.find_blob(id).map_err(gix_error)?;
    if blob.data.len() > GIX_FILE_LIMIT {
        return Ok(GixSide::TooLarge);
    }
    Ok(GixSide::Data(blob.take_data()))
}

fn gix_blob_at_index(repo: &gix::Repository, path: &[u8]) -> Result<GixSide, CoreError> {
    let index = repo.index_or_empty().map_err(gix_error)?;
    let Some(entry) = index.entry_by_path(path.as_bstr()) else {
        return Ok(GixSide::Missing);
    };
    read_gix_blob(repo, entry.id)
}

fn gix_blob_at_head(repo: &gix::Repository, path: &[u8]) -> Result<GixSide, CoreError> {
    let head = repo.head().map_err(gix_error)?;
    if head.is_unborn() {
        return Ok(GixSide::Missing);
    }
    let head_id = head.into_peeled_id().map_err(gix_error)?;
    let tree = repo
        .find_commit(head_id.detach())
        .map_err(gix_error)?
        .tree()
        .map_err(gix_error)?;
    let Some(entry) = tree
        .lookup_entry(gix_path_components(path))
        .map_err(gix_error)?
    else {
        return Ok(GixSide::Missing);
    };
    if matches!(
        entry.mode().kind(),
        gix::objs::tree::EntryKind::Tree | gix::objs::tree::EntryKind::Commit
    ) {
        return Ok(GixSide::Missing);
    }
    read_gix_blob(repo, entry.oid().to_owned())
}

fn gix_worktree_file(root: &Path, path: &[u8]) -> Result<GixSide, CoreError> {
    let target = root.join(gix_os_path(path));
    check_gix_escape(root, &target, path)?;
    let metadata = match std::fs::metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(GixSide::Missing),
        Err(error) => return Err(worktree_read_error(path, error)),
    };
    if metadata.is_dir() {
        return Err(CoreError::new(
            ErrorCode::Internal,
            format!("{} is a directory", String::from_utf8_lossy(path)),
        ));
    }
    if metadata.len() > GIX_FILE_LIMIT as u64 {
        return Ok(GixSide::TooLarge);
    }
    let mut file = std::fs::File::open(&target).map_err(|e| worktree_read_error(path, e))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.read_to_end(&mut bytes)
        .map_err(|e| worktree_read_error(path, e))?;
    if bytes.len() > GIX_FILE_LIMIT {
        return Ok(GixSide::TooLarge);
    }
    Ok(GixSide::Data(bytes))
}

fn check_gix_escape(root: &Path, target: &Path, path: &[u8]) -> Result<(), CoreError> {
    let mut probe = target;
    loop {
        match std::fs::canonicalize(probe) {
            Ok(resolved) => {
                if !resolved.starts_with(root) {
                    return Err(CoreError::new(
                        ErrorCode::InvalidParams,
                        format!("unsafe git path: {}", String::from_utf8_lossy(path)),
                    ));
                }
                return Ok(());
            }
            Err(_) => match probe.parent() {
                Some(parent) => probe = parent,
                None => return Ok(()),
            },
        }
    }
}

fn worktree_read_error(path: &[u8], error: std::io::Error) -> CoreError {
    let message = format!("cannot read {}: {error}", String::from_utf8_lossy(path));
    let code = if error.kind() == std::io::ErrorKind::PermissionDenied {
        ErrorCode::PermissionDenied
    } else {
        ErrorCode::Internal
    };
    CoreError::new(code, message)
}

/// Recent commit metadata through `gix`, newest first, with the same fields
/// and limit clamp as `git log --format=%h%x09%an%x09%ad%x09%s --date=short`.
fn gix_log(
    query: &Query<'_>,
    workspace_id: &str,
    root: &Path,
    generation: u64,
    params: &GitLogParams,
) -> Result<Option<GitLogResult>, CoreError> {
    query.check()?;
    let Some(repo) = discover_gix_repo(root)? else {
        return Ok(None);
    };
    let head = repo.head().map_err(gix_error)?;
    if head.is_unborn() {
        return Err(gix_error("current branch does not have any commits yet"));
    }
    let head_id = head.into_peeled_id().map_err(gix_error)?;
    let limit = (params.limit as usize).clamp(1, GIX_LOG_LIMIT);
    let commits = gix_log_entries(query, &repo, head_id.detach(), params.offset, limit)?;
    Ok(Some(GitLogResult {
        workspace_id: workspace_id.to_string(),
        generation,
        commits,
    }))
}

/// Walk history from `head` in Git's default `git log` order: newest
/// committer timestamp first, with commits that share a timestamp emitted in
/// the order they entered the queue (parents in commit order). `gix`'s
/// commit-time traversal treats equal timestamps as interchangeable and can
/// reorder them, so the queue is driven here with an explicit tie-breaker.
fn gix_log_entries(
    query: &Query<'_>,
    repo: &gix::Repository,
    head: gix::ObjectId,
    mut skip: u32,
    limit: usize,
) -> Result<Vec<GitCommitEntry>, CoreError> {
    query.check()?;
    use gix::prelude::ObjectIdExt;
    use std::cmp::Reverse;
    use std::collections::{BinaryHeap, HashSet};

    let mut queue: BinaryHeap<(i64, Reverse<u64>, gix::ObjectId)> = BinaryHeap::new();
    let mut seen = HashSet::new();
    let mut next_sequence = 0u64;
    seen.insert(head);
    queue.push((gix_commit_timestamp(repo, head)?, Reverse(0), head));
    let mut commits = Vec::new();
    while let Some((_, _, id)) = queue.pop() {
        #[cfg(test)]
        if let Some(checkpoint) = &query.checkpoint {
            checkpoint();
        }
        query.check()?;
        if commits.len() >= limit {
            break;
        }
        let commit = repo.find_commit(id).map_err(gix_error)?;
        if skip > 0 {
            skip -= 1;
        } else {
            let author = commit.author().map_err(gix_error)?;
            let date = author
                .time()
                .map_err(gix_error)?
                .format(gix::date::time::format::SHORT)
                .map_err(gix_error)?;
            let summary = commit.message().map_err(gix_error)?.summary();
            let subject = String::from_utf8_lossy(summary.as_ref()).into_owned();
            commits.push(GitCommitEntry {
                hash: id.attach(repo).shorten_or_id().to_string(),
                author: String::from_utf8_lossy(author.name).into_owned(),
                date,
                subject,
            });
        }
        for parent in commit.parent_ids() {
            query.check()?;
            let parent_id = parent.detach();
            if seen.insert(parent_id) {
                let parent_time = gix_commit_timestamp(repo, parent_id)?;
                next_sequence = next_sequence.saturating_add(1);
                queue.push((parent_time, Reverse(next_sequence), parent_id));
            }
        }
    }
    Ok(commits)
}

fn gix_commit_timestamp(repo: &gix::Repository, id: gix::ObjectId) -> Result<i64, CoreError> {
    let commit = repo.find_commit(id).map_err(gix_error)?;
    let committer = commit.committer().map_err(gix_error)?;
    Ok(committer.time().map_err(gix_error)?.seconds)
}

/// `git for-each-ref`'s `%(refname:short)` form: `refs/remotes/origin/HEAD`
/// shortens to `origin`, not `origin/HEAD`.
fn short_branch_name(full: &BStr) -> String {
    let bytes: &[u8] = full.as_ref();
    if let Some(rest) = bytes.strip_prefix(b"refs/remotes/") {
        if let Some(remote) = rest.strip_suffix(b"/HEAD") {
            return String::from_utf8_lossy(remote).into_owned();
        }
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(b"refs/heads/") {
        return String::from_utf8_lossy(rest).into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Local and remote-tracking branches through `gix`, with the same names,
/// upstream and divergence fields as `git for-each-ref`.
fn gix_branches(
    query: &Query<'_>,
    workspace_id: &str,
    root: &Path,
    generation: u64,
) -> Result<Option<GitBranchesResult>, CoreError> {
    query.check()?;
    let Some(repo) = discover_gix_repo(root)? else {
        return Ok(None);
    };
    let head_name = repo.head_name().map_err(gix_error)?;
    let mut entries: Vec<(Vec<u8>, GitBranchEntry)> = Vec::new();
    for reference in repo
        .references()
        .map_err(gix_error)?
        .all()
        .map_err(gix_error)?
    {
        query.check()?;
        let reference = reference.map_err(gix_error)?;
        let full_name = reference.name().as_bstr();
        let is_local = full_name.starts_with(b"refs/heads/");
        let is_remote = full_name.starts_with(b"refs/remotes/");
        if !is_local && !is_remote {
            continue;
        }
        let name = short_branch_name(full_name);
        let current = head_name
            .as_ref()
            .is_some_and(|head| head.as_bstr() == full_name);
        let mut upstream = None;
        let mut ahead = 0u32;
        let mut behind = 0u32;
        if is_local
            && let Some(Ok(tracking)) =
                reference.remote_tracking_ref_name(gix::remote::Direction::Fetch)
        {
            upstream = Some(short_branch_name(tracking.as_bstr()));
            if let Ok(local_id) = repo.rev_parse_single(reference.name().as_bstr())
                && let Ok(tracking_id) = repo.rev_parse_single(tracking.as_bstr())
            {
                ahead = count_commits(query, &repo, local_id.detach(), tracking_id.detach())
                    .unwrap_or(0);
                query.check()?;
                behind = count_commits(query, &repo, tracking_id.detach(), local_id.detach())
                    .unwrap_or(0);
            }
        }
        entries.push((
            full_name.to_vec(),
            GitBranchEntry {
                name,
                current,
                upstream,
                ahead,
                behind,
            },
        ));
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let branches = entries.into_iter().map(|(_, entry)| entry).collect();
    Ok(Some(GitBranchesResult {
        workspace_id: workspace_id.to_string(),
        generation,
        branches,
    }))
}

#[derive(Default)]
struct StatusEntry {
    index: char,
    worktree: char,
    orig_path: Option<String>,
    untracked: bool,
    conflict: bool,
    intent_to_add: bool,
}

impl StatusEntry {
    fn into_file(self, path: String) -> Option<GitFileEntry> {
        if self.untracked {
            return Some(GitFileEntry {
                path,
                orig_path: None,
                index: '?',
                worktree: '?',
                staged: false,
                unstaged: true,
                kind: "untracked".to_string(),
                label: "U".to_string(),
            });
        }
        let mut index = if self.index == '\0' { '.' } else { self.index };
        let mut worktree = if self.worktree == '\0' {
            '.'
        } else {
            self.worktree
        };
        if self.conflict {
            index = 'U';
            worktree = 'U';
        }
        if self.intent_to_add {
            index = 'A';
        }
        if index == '.' && worktree == '.' {
            return None;
        }
        let staged = index != '.' && index != '?';
        let unstaged = worktree != '.';
        let label_char = if unstaged && worktree != '?' {
            worktree
        } else {
            index
        };
        let (label, kind) = label_kind(label_char);
        Some(GitFileEntry {
            path,
            orig_path: self.orig_path,
            index,
            worktree,
            staged,
            unstaged,
            kind: kind.to_string(),
            label: label.to_string(),
        })
    }
}

fn label_kind(label_char: char) -> (&'static str, &'static str) {
    match label_char {
        'M' => ("M", "modified"),
        'A' => ("A", "added"),
        'D' => ("D", "deleted"),
        'R' => ("R", "renamed"),
        'C' => ("C", "copied"),
        'U' => ("!", "conflict"),
        '?' => ("U", "untracked"),
        'T' => ("T", "typechange"),
        '!' => ("I", "ignored"),
        _ => ("M", "modified"),
    }
}

fn prefix_for(root: &Path, workdir: &Path) -> String {
    match root.strip_prefix(workdir) {
        Ok(relative) => {
            let text = relative.to_string_lossy().replace('\\', "/");
            if text.is_empty() {
                String::new()
            } else {
                format!("{text}/")
            }
        }
        Err(_) => String::new(),
    }
}

fn workspace_path(path: &BStr, prefix: &str) -> Option<String> {
    let bytes: &[u8] = path.as_ref();
    let relative = if prefix.is_empty() {
        bytes
    } else {
        bytes.strip_prefix(prefix.as_bytes())?
    };
    if relative.is_empty() {
        None
    } else {
        Some(gix_status_path(relative))
    }
}

/// Render workspace-relative path bytes with the same representation as the
/// `cob-git` status parser: plain UTF-8 stays as-is, while control characters,
/// a leading quote, or non-UTF-8 bytes are C-quoted like Git's `core.quotePath`.
fn gix_status_path(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        let needs_quote = text.starts_with('"') || text.chars().any(char::is_control);
        if !needs_quote {
            return text.to_string();
        }
    }
    let mut quoted = String::from("\"");
    for &byte in bytes {
        match byte {
            b'"' | b'\\' => {
                quoted.push('\\');
                quoted.push(byte as char);
            }
            0x07 => quoted.push_str("\\a"),
            0x08 => quoted.push_str("\\b"),
            b'\t' => quoted.push_str("\\t"),
            b'\n' => quoted.push_str("\\n"),
            0x0b => quoted.push_str("\\v"),
            0x0c => quoted.push_str("\\f"),
            b'\r' => quoted.push_str("\\r"),
            0x20..=0x7e => quoted.push(byte as char),
            _ => quoted.push_str(&format!("\\{byte:03o}")),
        }
    }
    quoted.push('"');
    quoted
}

fn count_commits(
    query: &Query<'_>,
    repo: &gix::Repository,
    tip: gix::ObjectId,
    hidden: gix::ObjectId,
) -> Result<u32, CoreError> {
    query.check()?;
    let mut count = 0u32;
    let walk = repo
        .rev_walk([tip])
        .with_hidden([hidden])
        .all()
        .map_err(gix_error)?;
    for commit in walk {
        query.check()?;
        commit.map_err(gix_error)?;
        count = count.saturating_add(1);
    }
    Ok(count)
}

fn gix_operation(repo: &gix::Repository) -> &'static str {
    let git_dir = repo.git_dir();
    if git_dir.join("MERGE_HEAD").is_file() {
        GitOperation::Merge.label()
    } else if git_dir.join("rebase-merge").is_dir() || git_dir.join("rebase-apply").is_dir() {
        GitOperation::Rebase.label()
    } else if git_dir.join("CHERRY_PICK_HEAD").is_file() {
        GitOperation::CherryPick.label()
    } else if git_dir.join("REVERT_HEAD").is_file() {
        GitOperation::Revert.label()
    } else {
        GitOperation::None.label()
    }
}

fn gix_error(error: impl std::fmt::Display) -> CoreError {
    CoreError::new(
        cob_server_protocol::ErrorCode::Internal,
        format!("gix: {error}"),
    )
}

// Keep GitError referenced so the fallback signature stays explicit.
#[allow(dead_code)]
fn _git_error_marker(error: GitError) -> CoreError {
    CoreError::from_git(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    fn run_git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap_or_else(|error| panic!("cannot run git {args:?}: {error}"));
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn temp_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        run_git(&path, &["init"]);
        run_git(&path, &["config", "user.email", "test@example.com"]);
        run_git(&path, &["config", "user.name", "Test"]);
        run_git(&path, &["config", "core.autocrlf", "false"]);
        std::fs::write(path.join("tracked.txt"), "one\n").unwrap();
        run_git(&path, &["add", "tracked.txt"]);
        run_git(&path, &["commit", "-m", "initial"]);
        (dir, path)
    }

    #[test]
    fn review_hunks_serialize_versions_and_apply_only_the_selected_change() {
        use cob_server_protocol::{GitAction, HunkAction};
        let (_dir, root) = temp_repo();
        let sub = root.join("sub folder");
        std::fs::create_dir(&sub).unwrap();
        let name = "示例 file.txt";
        let file = sub.join(name);
        // Exactly seven context lines leave a single untouched line
        // between the two three-line windows. Operations stay independent.
        let base = format!(
            "\u{feff}first\n{}last",
            (1..=7).map(|i| format!("line{i}\n")).collect::<String>()
        );
        std::fs::write(&file, &base).unwrap();
        run_git(&root, &["add", "."]);
        run_git(&root, &["commit", "-m", "source"]);
        let edit = base.replace("first", "first change").replace("last", "last change").replace('\n', "\r\n");
        std::fs::write(&file, &edit).unwrap();
        let read = |staged| diff("ws", &sub, 1, GitDiffParams {
            workspace_id: "ws".into(), path: name.into(), orig_path: None, staged
        }).unwrap();
        let mutate = |view: &GitDiffResult, index, op| action(&sub, GitAction::Hunk {
            path: view.path.clone(), revision: view.review_id.clone().unwrap(), index, action: op
        });
        let original = read(false);
        assert_eq!(original.text.matches("@@ -").count(), 2);
        assert!(!original.text.contains("line4\n"));
        let context = original
            .context
            .as_ref()
            .expect("complete text is expandable");
        let full = context.patch.as_deref().unwrap();
        assert!(full.contains(" line4\n"));
        assert_eq!(full.matches("@@ -").count(), 2);
        assert!(!context.old_final_lf && !context.new_final_lf);
        assert!(mutate(&original, 2, HunkAction::Stage).is_err());
        assert!(mutate(&original, 0, HunkAction::Unstage).is_err());
        mutate(&original, 0, HunkAction::Stage).unwrap();
        let staged = read(true);
        assert!(staged.text.contains("+first change"));
        assert!(!staged.text.contains("last change"));
        assert!(read(false).text.contains("+last change"));
        assert_eq!(mutate(&original, 0, HunkAction::Revert).unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), edit);
        mutate(&staged, 0, HunkAction::Unstage).unwrap();
        assert!(read(true).text.is_empty());
        let latest = read(false);
        mutate(&latest, 1, HunkAction::Revert).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), edit.replace("last change", "last"));
        let stale = read(false);
        std::fs::write(&file, "edited elsewhere\n").unwrap();
        assert_eq!(mutate(&stale, 0, HunkAction::Stage).unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "edited elsewhere\n");
    }

    #[test]
    fn review_untracked_discard_requires_current_content_and_one_whole_file_hunk() {
        use cob_server_protocol::{GitAction, HunkAction};
        let (_dir, root) = temp_repo();
        let path = "new file.txt";
        let file = root.join(path);
        std::fs::write(&file, "new\n").unwrap();
        let read = || {
            diff(
                "ws",
                &root,
                1,
                GitDiffParams {
                    workspace_id: "ws".into(),
                    path: path.into(),
                    orig_path: None,
                    staged: false,
                },
            )
            .unwrap()
        };
        let discard = |view: &GitDiffResult, index| {
            action(
                &root,
                GitAction::Hunk {
                    path: view.path.clone(),
                    revision: view.review_id.clone().unwrap(),
                    index,
                    action: HunkAction::Revert,
                },
            )
        };
        let view = read();
        let context = view.context.as_ref().unwrap();
        assert!(
            context.patch.is_none(),
            "the compact patch already contains all the text"
        );
        assert!(context.new_final_lf);
        assert!(discard(&view, 1).is_err());
        std::fs::write(&file, "a newer edit\n").unwrap();
        assert_eq!(discard(&view, 0).unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "a newer edit\n");
        discard(&read(), 0).unwrap();
        assert!(!file.exists());
        assert_eq!(
            std::fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "one\n"
        );
    }

    #[test]
    fn history_and_stash_keep_unchanged_lines_for_expansion() {
        let (_dir, root) = temp_repo();
        let path = root.join("tracked.txt");
        let baseline = (0..100).map(|i| format!("line {i}\n")).collect::<String>();
        std::fs::write(&path, &baseline).unwrap();
        run_git(&root, &["commit", "-am", "source"]);
        let edited = baseline.replace("line 48\n", "changed\n");
        std::fs::write(&path, &edited).unwrap();
        run_git(&root, &["stash", "push", "-m", "change"]);
        let stash = repository(&root).unwrap().stashes[0].commit.clone();
        let stashed = stash_show("ws", &root, 0, &stash).unwrap();
        std::fs::write(&path, &edited).unwrap();
        run_git(&root, &["commit", "-am", "changed"]);
        let committed = show_native(
            "ws",
            &root,
            1,
            GitShowParams {
                workspace_id: "ws".into(),
                revision: "HEAD".into(),
            },
        )
        .unwrap();
        for view in [stashed, committed] {
            assert!(view.patch.contains(" line 0\n"), "{}", view.patch);
            assert!(view.patch.contains(" line 99\n"));
            assert!(view.patch.contains("+changed\n"));
        }
    }

    #[test]
    fn review_repository_stashes_use_commit_ids_and_conflict_resolution_checks_the_index() {
        use cob_server_protocol::{GitAction, ConflictResolution};
        let (_dir, root) = temp_repo();
        let file = root.join("tracked.txt");
        std::fs::write(&file, "two\n").unwrap();
        action(&root, GitAction::Stash { message: "first".into(), include_untracked: false }).unwrap();
        let info = repository(&root).unwrap();
        assert!(info.branches.iter().any(|b| b.current));
        assert!(info.worktrees.iter().any(|t| t.current));
        let commit = info.stashes[0].commit.clone();
        let patch = stash_show("ws", &root, 0, &commit).unwrap();
        assert!(patch.patch.contains("+two"));
        assert!(action(&root, GitAction::Resolve { path: "tracked.txt".into(), resolution: ConflictResolution::Theirs }).is_err());
        action(&root, GitAction::ApplyStash { commit: commit.clone(), pop: true }).unwrap();
        assert!(action(&root, GitAction::DropStash { commit }).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "two\n");
    }

    #[test]
    fn cancellation_stops_history_walk_and_releases_callback() {
        let (_dir, path) = temp_repo();
        let signal = CancelSignal::new((false, None));
        let (entered, ready) = std::sync::mpsc::sync_channel(0);
        let (resume, wait) = std::sync::mpsc::sync_channel(0);
        std::thread::scope(|scope| {
            let mut query = Query::new(Some(&signal)).unwrap();
            let weak = Arc::downgrade(&query.interrupted);
            query.checkpoint = Some(Box::new(move || {
                entered.send(()).unwrap();
                wait.recv().unwrap();
            }));
            let worker = scope.spawn(move || {
                query.log(
                    "ws",
                    &path,
                    0,
                    GitLogParams {
                        offset: 0,
                        workspace_id: "ws".into(),
                        limit: 10,
                    },
                )
            });
            ready
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            let callback = {
                let mut slot = signal.lock().unwrap();
                slot.0 = true;
                slot.1.take().unwrap()
            };
            callback();
            resume.send(()).unwrap();
            assert_eq!(
                worker.join().unwrap().unwrap_err().code,
                ErrorCode::Cancelled
            );
            assert!(weak.upgrade().is_none());
        });
        let live = CancelSignal::new((false, None));
        drop(Query::new(Some(&live)).unwrap());
        assert!(live.lock().unwrap().1.is_none());
    }

    #[test]
    fn gix_status_reports_staged_unstaged_untracked_and_ignored() {
        let (_dir, path) = temp_repo();
        std::fs::write(path.join("tracked.txt"), "one\ntwo\n").unwrap();
        std::fs::write(path.join("staged.txt"), "staged\n").unwrap();
        run_git(&path, &["add", "staged.txt"]);
        std::fs::write(path.join("new.txt"), "untracked\n").unwrap();
        std::fs::write(path.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(path.join("ignored.txt"), "ignored\n").unwrap();

        let status = gix_status(&Query::default(), "ws-1", &path, 7)
            .unwrap()
            .expect("repository detected");
        assert!(status.is_repo);
        assert_eq!(status.generation, 7);
        assert_eq!(status.workspace_id, "ws-1");
        assert!(!status.branch.is_empty());

        let find = |name: &str| status.files.iter().find(|file| file.path == name);
        let tracked = find("tracked.txt").expect("tracked.txt modified");
        assert_eq!(tracked.worktree, 'M');
        assert!(tracked.unstaged);
        assert!(!tracked.staged);

        let staged = find("staged.txt").expect("staged.txt added");
        assert_eq!(staged.index, 'A');
        assert!(staged.staged);

        let untracked = find("new.txt").expect("new.txt untracked");
        assert_eq!(untracked.kind, "untracked");
        assert_eq!(untracked.label, "U");

        assert!(
            status
                .ignored
                .iter()
                .any(|entry| entry == "ignored.txt" || entry == "ignored.txt/"),
            "ignored entries: {:?}",
            status.ignored
        );
        // `.gitignore` itself is untracked.
        assert!(find(".gitignore").is_some());
    }

    #[test]
    fn status_falls_back_and_handles_non_repository() {
        let dir = tempfile::tempdir().unwrap();
        if gix::discover(dir.path()).is_ok() {
            // The test temp directory lives inside another repository (for
            // example when TEMP points into this workspace); a subdirectory
            // of a work tree is legitimately part of that repository.
            return;
        }
        let status = status("ws-1", dir.path(), 0).unwrap();
        assert!(!status.is_repo);
        assert!(status.files.is_empty());

        let error = diff(
            "ws-1",
            dir.path(),
            0,
            GitDiffParams {
                workspace_id: "ws-1".into(),
                path: "a.txt".into(),
                orig_path: None,
                staged: false,
            },
        )
        .unwrap_err();
        assert_eq!(error.code, cob_server_protocol::ErrorCode::NotARepository);
    }

    #[test]
    fn diff_log_and_branches_use_unified_model() {
        let (_dir, path) = temp_repo();
        std::fs::write(path.join("tracked.txt"), "one\ntwo\n").unwrap();
        let diff = diff(
            "ws-1",
            &path,
            4,
            GitDiffParams {
                workspace_id: "ws-1".into(),
                path: "tracked.txt".into(),
                orig_path: None,
                staged: false,
            },
        )
        .unwrap();
        assert_eq!(diff.generation, 4);
        assert!(diff.text.contains("+two"));
        assert!(!diff.binary);

        let log_result = log(
            "ws-1",
            &path,
            4,
            GitLogParams {
                offset: 0,
                workspace_id: "ws-1".into(),
                limit: 5,
            },
        )
        .unwrap();
        assert_eq!(log_result.commits.len(), 1);
        assert_eq!(log_result.commits[0].subject, "initial");

        let branches = Query::default().branches("ws-1", &path, 4).unwrap();
        assert!(branches.branches.iter().any(|branch| branch.current));

        let error = log(
            "ws-1",
            &path,
            4,
            GitLogParams {
                offset: 0,
                workspace_id: "ws-1".into(),
                limit: 0,
            },
        )
        .unwrap_err();
        assert_eq!(error.code, cob_server_protocol::ErrorCode::InvalidParams);
    }

    #[test]
    fn mutations_stage_unstage_discard_commit_and_branches() {
        let (_dir, path) = temp_repo();
        let staged_params = |paths: &[&str], all: bool| GitPathsParams {
            workspace_id: "ws-1".into(),
            paths: paths.iter().map(|path| path.to_string()).collect(),
            all,
            idempotency_key: None,
        };

        std::fs::write(path.join("tracked.txt"), "one\ntwo\n").unwrap();
        stage(&path, staged_params(&["tracked.txt"], false)).unwrap();
        let current = status("ws-1", &path, 0).unwrap();
        let tracked = current
            .files
            .iter()
            .find(|file| file.path == "tracked.txt")
            .unwrap();
        assert_eq!(tracked.index, 'M');
        assert!(tracked.staged);

        unstage(&path, staged_params(&["tracked.txt"], false)).unwrap();
        let current = status("ws-1", &path, 0).unwrap();
        let tracked = current
            .files
            .iter()
            .find(|file| file.path == "tracked.txt")
            .unwrap();
        assert_eq!(tracked.index, '.');
        assert_eq!(tracked.worktree, 'M');

        // Discarding the staged copy restores both index and working tree.
        stage(&path, staged_params(&["tracked.txt"], false)).unwrap();
        discard(
            &path,
            GitDiscardParams {
                workspace_id: "ws-1".into(),
                paths: vec!["tracked.txt".into()],
                staged: true,
                idempotency_key: None,
            },
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(path.join("tracked.txt")).unwrap(),
            "one\n"
        );
        let current = status("ws-1", &path, 0).unwrap();
        assert!(current.files.iter().all(|file| file.path != "tracked.txt"));

        // Discarding an untracked path removes it.
        std::fs::write(path.join("new.txt"), "new\n").unwrap();
        discard(
            &path,
            GitDiscardParams {
                workspace_id: "ws-1".into(),
                paths: vec!["new.txt".into()],
                staged: false,
                idempotency_key: None,
            },
        )
        .unwrap();
        assert!(!path.join("new.txt").exists());

        std::fs::write(path.join("tracked.txt"), "one\nthree\n").unwrap();
        stage(&path, staged_params(&[], true)).unwrap();
        let error = commit(
            "ws-1",
            &path,
            GitCommitParams {
                workspace_id: "ws-1".into(),
                message: "   ".into(),
                amend: false,
                all: false,
                sign_off: false,
                no_verify: false,
                allow_empty: false,
                idempotency_key: None,
            },
        )
        .unwrap_err();
        assert_eq!(error.code, cob_server_protocol::ErrorCode::InvalidParams);

        let result = commit(
            "ws-1",
            &path,
            GitCommitParams {
                workspace_id: "ws-1".into(),
                message: "second".into(),
                amend: false,
                all: false,
                sign_off: false,
                no_verify: false,
                allow_empty: false,
                idempotency_key: None,
            },
        )
        .unwrap();
        assert_eq!(result.workspace_id, "ws-1");
        assert!(!result.hash.is_empty());
        let log_result = log(
            "ws-1",
            &path,
            0,
            GitLogParams {
                offset: 0,
                workspace_id: "ws-1".into(),
                limit: 5,
            },
        )
        .unwrap();
        assert_eq!(log_result.commits[0].subject, "second");

        let initial_branch = status("ws-1", &path, 0).unwrap().branch;
        branch_create(
            &path,
            GitBranchParams {
                workspace_id: "ws-1".into(),
                name: "feature".into(),
                idempotency_key: None,
            },
        )
        .unwrap();
        assert_eq!(status("ws-1", &path, 0).unwrap().branch, "feature");

        branch_switch(
            &path,
            GitBranchParams {
                workspace_id: "ws-1".into(),
                name: initial_branch.clone(),
                idempotency_key: None,
            },
        )
        .unwrap();
        branch_delete(
            &path,
            GitBranchDeleteParams {
                workspace_id: "ws-1".into(),
                name: "feature".into(),
                force: false,
                idempotency_key: None,
            },
        )
        .unwrap();

        let duplicate = branch_create(
            &path,
            GitBranchParams {
                workspace_id: "ws-1".into(),
                name: initial_branch,
                idempotency_key: None,
            },
        )
        .unwrap_err();
        assert_eq!(
            duplicate.code,
            cob_server_protocol::ErrorCode::AlreadyExists
        );

        let missing = branch_switch(
            &path,
            GitBranchParams {
                workspace_id: "ws-1".into(),
                name: "no-such-branch".into(),
                idempotency_key: None,
            },
        )
        .unwrap_err();
        assert_eq!(missing.code, cob_server_protocol::ErrorCode::NotFound);

        let empty_path = stage(&path, staged_params(&[""], false)).unwrap_err();
        assert_eq!(
            empty_path.code,
            cob_server_protocol::ErrorCode::InvalidParams
        );
    }

    #[test]
    fn diff_handles_untracked_and_renamed_paths() {
        let (_dir, path) = temp_repo();
        std::fs::write(path.join("new.txt"), "brand new\n").unwrap();
        let untracked = diff(
            "ws-1",
            &path,
            0,
            GitDiffParams {
                workspace_id: "ws-1".into(),
                path: "new.txt".into(),
                orig_path: None,
                staged: false,
            },
        )
        .unwrap();
        assert!(untracked.text.contains("+brand new"));

        run_git(&path, &["mv", "tracked.txt", "renamed.txt"]);
        std::fs::write(path.join("renamed.txt"), "one\nrenamed\n").unwrap();
        run_git(&path, &["add", "renamed.txt"]);
        let renamed = diff(
            "ws-1",
            &path,
            0,
            GitDiffParams {
                workspace_id: "ws-1".into(),
                path: "renamed.txt".into(),
                orig_path: Some("tracked.txt".into()),
                staged: true,
            },
        )
        .unwrap();
        assert!(renamed.text.contains("a/tracked.txt"));
        assert!(renamed.text.contains("b/renamed.txt"));
        assert!(renamed.text.contains("+renamed"));
    }

    #[test]
    fn show_commit_detail_and_patch_limit() {
        let (_dir, path) = temp_repo();
        let shown = Query::default()
            .show(
                "ws-1",
                &path,
                3,
                GitShowParams {
                    workspace_id: "ws-1".into(),
                    revision: "HEAD".into(),
                },
            )
            .unwrap();
        assert_eq!(shown.generation, 3);
        assert!(!shown.hash.is_empty());
        assert!(shown.message.contains("initial"));
        assert!(shown.patch.contains("tracked.txt"));
        assert!(!shown.truncated);

        let empty = Query::default()
            .show(
                "ws-1",
                &path,
                0,
                GitShowParams {
                    workspace_id: "ws-1".into(),
                    revision: "   ".into(),
                },
            )
            .unwrap_err();
        assert_eq!(empty.code, cob_server_protocol::ErrorCode::InvalidParams);
        let invalid = Query::default()
            .show(
                "ws-1",
                &path,
                0,
                GitShowParams {
                    workspace_id: "ws-1".into(),
                    revision: "--evil".into(),
                },
            )
            .unwrap_err();
        assert_eq!(invalid.code, cob_server_protocol::ErrorCode::InvalidParams);

        let oversized = "é".repeat(MAX_PATCH_BYTES / 2 + 16);
        let (patch, truncated) = truncate_patch(oversized);
        assert!(truncated);
        assert!(patch.len() <= MAX_PATCH_BYTES);
        assert!(std::str::from_utf8(patch.as_bytes()).is_ok());
    }

    #[test]
    fn subdirectory_workspace_gets_relative_paths() {
        let (_dir, path) = temp_repo();
        let sub = path.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("inside.txt"), "x\n").unwrap();
        std::fs::write(path.join("outside.txt"), "y\n").unwrap();
        let sub = std::fs::canonicalize(&sub).unwrap();
        let status = gix_status(&Query::default(), "ws-1", &sub, 1)
            .unwrap()
            .unwrap();
        assert!(status.files.iter().any(|file| file.path == "inside.txt"));
        assert!(
            status
                .files
                .iter()
                .all(|file| !file.path.contains("outside"))
        );
        assert!(status.files.iter().all(|file| !file.path.contains("..")));
    }

    fn run_git_dated(dir: &Path, args: &[&str], date: &str) {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .output()
            .unwrap_or_else(|error| panic!("cannot run git {args:?}: {error}"));
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_output(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap_or_else(|error| panic!("cannot run git {args:?}: {error}"));
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn gix_diff_matches_system_git_for_worktree_index_and_rename() {
        let (_dir, path) = temp_repo();
        std::fs::write(path.join("tracked.txt"), "one\ntwo\n").unwrap();
        std::fs::write(path.join("new.txt"), "brand new\n").unwrap();

        let unstaged_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "tracked.txt".into(),
            orig_path: None,
            staged: false,
        };
        let gix_unstaged = gix_diff(&Query::default(), "ws-1", &path, 5, &unstaged_params)
            .unwrap()
            .expect("gix diff result");
        let git_unstaged =
            diff_with_git(&Query::default(), "ws-1", &path, 5, unstaged_params).unwrap();
        assert_eq!(gix_unstaged, git_unstaged);
        assert!(gix_unstaged.text.contains("+two"));
        assert!(!gix_unstaged.binary);
        assert!(!gix_unstaged.truncated);

        let untracked_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "new.txt".into(),
            orig_path: None,
            staged: false,
        };
        let gix_untracked = gix_diff(&Query::default(), "ws-1", &path, 5, &untracked_params)
            .unwrap()
            .expect("gix untracked diff");
        let git_untracked =
            diff_with_git(&Query::default(), "ws-1", &path, 5, untracked_params).unwrap();
        assert_eq!(gix_untracked, git_untracked);
        assert!(gix_untracked.text.contains("+brand new"));

        run_git(&path, &["mv", "tracked.txt", "renamed.txt"]);
        std::fs::write(path.join("renamed.txt"), "one\nrenamed\n").unwrap();
        run_git(&path, &["add", "renamed.txt"]);
        let staged_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "renamed.txt".into(),
            orig_path: Some("tracked.txt".into()),
            staged: true,
        };
        let gix_staged = gix_diff(&Query::default(), "ws-1", &path, 5, &staged_params)
            .unwrap()
            .expect("gix staged diff");
        let git_staged = diff_with_git(&Query::default(), "ws-1", &path, 5, staged_params).unwrap();
        assert_eq!(gix_staged, git_staged);
        assert!(gix_staged.text.contains("a/tracked.txt"));
        assert!(gix_staged.text.contains("b/renamed.txt"));
        assert!(gix_staged.text.contains("+renamed"));
    }

    #[test]
    fn gix_diff_reports_binary_and_truncated_sides() {
        let (_dir, path) = temp_repo();
        std::fs::write(path.join("tracked.txt"), b"one\0two\n").unwrap();
        let binary_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "tracked.txt".into(),
            orig_path: None,
            staged: false,
        };
        let binary = gix_diff(&Query::default(), "ws-1", &path, 0, &binary_params)
            .unwrap()
            .expect("gix binary diff");
        let git_binary = diff_with_git(&Query::default(), "ws-1", &path, 0, binary_params).unwrap();
        assert_eq!(binary, git_binary);
        assert!(binary.binary);
        assert!(binary.text.is_empty());

        let large = vec![b'a'; GIX_FILE_LIMIT + 1];
        std::fs::write(path.join("tracked.txt"), &large).unwrap();
        let truncated_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "tracked.txt".into(),
            orig_path: None,
            staged: false,
        };
        let truncated = gix_diff(&Query::default(), "ws-1", &path, 0, &truncated_params)
            .unwrap()
            .expect("gix truncated diff");
        assert!(truncated.truncated);
        assert!(!truncated.binary);
        assert!(truncated.text.is_empty());
    }

    #[test]
    fn gix_log_matches_system_git_order_fields_and_limit() {
        let (_dir, path) = temp_repo();
        std::fs::write(path.join("tracked.txt"), "two\n").unwrap();
        run_git(&path, &["add", "tracked.txt"]);
        run_git_dated(
            &path,
            &[
                "commit",
                "-m",
                "second subject\ncontinued line\n\nbody text",
            ],
            "2030-01-02T03:04:05+0000",
        );
        std::fs::write(path.join("tracked.txt"), "three\n").unwrap();
        run_git(&path, &["add", "tracked.txt"]);
        run_git_dated(
            &path,
            &["commit", "-m", "third"],
            "2031-02-03T04:05:06+0000",
        );

        let params = GitLogParams {
            offset: 0,
            workspace_id: "ws-1".into(),
            limit: 10,
        };
        let gix_result = gix_log(&Query::default(), "ws-1", &path, 6, &params)
            .unwrap()
            .expect("gix log result");
        let git_result = log_with_git(&Query::default(), "ws-1", &path, 6, params.clone()).unwrap();
        assert_eq!(gix_result, git_result);
        assert_eq!(gix_result.generation, 6);
        assert_eq!(gix_result.commits.len(), 3);
        assert_eq!(gix_result.commits[0].subject, "third");
        assert_eq!(
            gix_result.commits[1].subject,
            "second subject continued line"
        );
        assert_eq!(gix_result.commits[2].subject, "initial");
        assert!(gix_result.commits[0].date.starts_with("2031-02-03"));
        assert_eq!(gix_result.commits[0].author, "Test");
        assert!(!gix_result.commits[0].hash.is_empty());

        let limited = gix_log(
            &Query::default(),
            "ws-1",
            &path,
            6,
            &GitLogParams {
                offset: 0,
                workspace_id: "ws-1".into(),
                limit: 1,
            },
        )
        .unwrap()
        .expect("gix limited log");
        assert_eq!(limited.commits.len(), 1);
        assert_eq!(limited.commits[0].subject, "third");
    }

    #[test]
    fn gix_branches_match_system_git_with_upstream_divergence() {
        let (_dir, path) = temp_repo();
        let main = git_output(&path, &["rev-parse", "--abbrev-ref", "HEAD"]);
        let base = git_output(&path, &["rev-parse", "HEAD"]);

        run_git(&path, &["branch", "feature", &base]);
        std::fs::write(path.join("tracked.txt"), "local\n").unwrap();
        run_git(&path, &["add", "tracked.txt"]);
        run_git_dated(
            &path,
            &["commit", "-m", "local"],
            "2030-03-01T00:00:00+0000",
        );

        run_git(
            &path,
            &[
                "remote",
                "add",
                "origin",
                "https://example.invalid/repo.git",
            ],
        );
        run_git(
            &path,
            &["config", &format!("branch.{main}.remote"), "origin"],
        );
        run_git(
            &path,
            &["config", &format!("branch.{main}.merge"), "refs/heads/main"],
        );
        run_git(&path, &["update-ref", "refs/remotes/origin/main", &base]);
        run_git(
            &path,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );

        // A diverged remote tip: both sides have one commit since the base.
        run_git(&path, &["checkout", "feature"]);
        std::fs::write(path.join("tracked.txt"), "remote\n").unwrap();
        run_git(&path, &["add", "tracked.txt"]);
        run_git_dated(
            &path,
            &["commit", "-m", "remote"],
            "2030-03-02T00:00:00+0000",
        );
        let remote_tip = git_output(&path, &["rev-parse", "HEAD"]);
        run_git(&path, &["checkout", &main]);
        run_git(
            &path,
            &["update-ref", "refs/remotes/origin/main", &remote_tip],
        );

        let gix_result = gix_branches(&Query::default(), "ws-1", &path, 9)
            .unwrap()
            .expect("gix branches result");
        let git_result = branches_with_git(&Query::default(), "ws-1", &path, 9).unwrap();
        assert_eq!(gix_result, git_result);

        let current = gix_result
            .branches
            .iter()
            .find(|branch| branch.current)
            .expect("current branch");
        assert_eq!(current.name, main);
        assert_eq!(current.upstream.as_deref(), Some("origin/main"));
        assert_eq!(current.ahead, 1);
        assert_eq!(current.behind, 1);

        let feature = gix_result
            .branches
            .iter()
            .find(|branch| branch.name == "feature")
            .expect("feature branch");
        assert!(!feature.current);
        assert_eq!(feature.upstream, None);
        assert_eq!(feature.ahead, 0);
        assert_eq!(feature.behind, 0);

        let remote = gix_result
            .branches
            .iter()
            .find(|branch| branch.name == "origin/main")
            .expect("remote tracking branch");
        assert!(!remote.current);
        assert_eq!(remote.upstream, None);
    }

    #[test]
    fn gix_diff_resolves_subdirectory_workspace_and_rejects_bad_paths() {
        let (_dir, path) = temp_repo();
        let sub = path.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("inside.txt"), "base\n").unwrap();
        run_git(&path, &["add", "sub/inside.txt"]);
        run_git(&path, &["commit", "-m", "add inside"]);
        std::fs::write(sub.join("inside.txt"), "base\nchanged\n").unwrap();
        let sub = std::fs::canonicalize(&sub).unwrap();

        let params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "inside.txt".into(),
            orig_path: None,
            staged: false,
        };
        let gix_result = gix_diff(&Query::default(), "ws-1", &sub, 2, &params)
            .unwrap()
            .expect("gix subdirectory diff");
        let git_result = diff_with_git(&Query::default(), "ws-1", &sub, 2, params).unwrap();
        assert_eq!(gix_result, git_result);
        assert!(gix_result.text.contains("+changed"));

        let bad = diff(
            "ws-1",
            &sub,
            2,
            GitDiffParams {
                workspace_id: "ws-1".into(),
                path: "../outside".into(),
                orig_path: None,
                staged: false,
            },
        )
        .unwrap_err();
        assert_eq!(bad.code, ErrorCode::InvalidParams);
    }

    #[test]
    fn gix_queries_reject_non_repositories() {
        let dir = tempfile::tempdir().unwrap();
        if gix::discover(dir.path()).is_ok() {
            return;
        }
        let branches_error = Query::default()
            .branches("ws-1", dir.path(), 0)
            .unwrap_err();
        assert_eq!(branches_error.code, ErrorCode::NotARepository);
        let log_error = log(
            "ws-1",
            dir.path(),
            0,
            GitLogParams {
                offset: 0,
                workspace_id: "ws-1".into(),
                limit: 5,
            },
        )
        .unwrap_err();
        assert_eq!(log_error.code, ErrorCode::NotARepository);
    }

    fn canonical(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap()
    }

    fn init_repo(path: &Path, branch: &str) {
        std::fs::create_dir_all(path).unwrap();
        run_git(path, &["init", "-q"]);
        run_git(
            path,
            &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
        );
        run_git(path, &["config", "user.email", "test@example.com"]);
        run_git(path, &["config", "user.name", "Test"]);
        run_git(path, &["config", "core.autocrlf", "false"]);
    }

    fn assert_gix_diff_matches_git(
        gix_outcome: Result<Option<GitDiffResult>, CoreError>,
        git_outcome: Result<GitDiffResult, CoreError>,
    ) {
        match (gix_outcome, git_outcome) {
            (Ok(Some(gix)), Ok(git)) => assert_eq!(gix, git),
            (Err(gix), Err(git)) => assert_eq!(gix.code, git.code),
            (gix, git) => panic!("gix diff outcome {gix:?} differs from git {git:?}"),
        }
    }

    fn commit_tree(dir: &Path, tree: &str, parents: &[&str], message: &str, date: &str) -> String {
        let mut command = Command::new("git");
        command.arg("-C").arg(dir).arg("commit-tree").arg(tree);
        for parent in parents {
            command.args(["-p", parent]);
        }
        command
            .args(["-m", message])
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date);
        let output = command.output().expect("run git commit-tree");
        assert!(
            output.status.success(),
            "git commit-tree failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Write `count` linear commits with increasing timestamps using one
    /// `git fast-import` process, then point HEAD's branch at the newest tip.
    fn create_linear_history(path: &Path, count: usize) {
        use std::io::Write;

        let mut stream = String::new();
        stream.push_str("blob\nmark :1\ndata 2\nx\n\n");
        for index in 0..count {
            let mark = index + 2;
            let seconds = 1_700_000_000 + index as i64;
            let message = format!("commit {index}\n");
            stream.push_str("commit refs/heads/import-tip\n");
            stream.push_str(&format!("mark :{mark}\n"));
            stream.push_str(&format!("author Test <test@example.com> {seconds} +0000\n"));
            stream.push_str(&format!(
                "committer Test <test@example.com> {seconds} +0000\n"
            ));
            stream.push_str(&format!("data {}\n{}\n", message.len(), message));
            if index > 0 {
                stream.push_str(&format!("from :{}\n", mark - 1));
            }
            stream.push_str("M 100644 :1 tracked.txt\n\n");
        }
        let mut child = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(["fast-import", "--quiet"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn git fast-import");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stream.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "git fast-import failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let tip = git_output(path, &["rev-parse", "refs/heads/import-tip"]);
        let head_ref = git_output(path, &["symbolic-ref", "HEAD"]);
        run_git(path, &["update-ref", head_ref.trim(), &tip]);
        run_git(path, &["update-ref", "-d", "refs/heads/import-tip"]);
    }

    #[test]
    fn gix_status_and_diff_match_git_cli_with_gitattributes_text_eol() {
        let (_dir, path) = temp_repo();
        let canon = canonical(&path);
        std::fs::write(
            path.join(".gitattributes"),
            "*.crlf text eol=crlf\n*.lf text eol=lf\n",
        )
        .unwrap();
        std::fs::write(path.join("win.crlf"), "one\ntwo\n").unwrap();
        std::fs::write(path.join("unix.lf"), "one\ntwo\n").unwrap();
        run_git(&path, &["add", "."]);
        run_git(&path, &["commit", "-qm", "attributes"]);
        std::fs::remove_file(path.join("win.crlf")).unwrap();
        run_git(&path, &["checkout", "--", "win.crlf"]);
        assert_eq!(
            std::fs::read(path.join("win.crlf")).unwrap(),
            b"one\r\ntwo\r\n"
        );

        let gix_clean = gix_status(&Query::default(), "ws-1", &canon, 1)
            .unwrap()
            .unwrap();
        let git_clean = status_with_git(&Query::default(), "ws-1", &canon, 1).unwrap();
        assert_eq!(gix_clean, git_clean);
        assert!(gix_clean.files.is_empty(), "{:?}", gix_clean.files);

        std::fs::write(path.join("win.crlf"), b"one\r\ntwo\r\nthree\r\n").unwrap();
        let gix_dirty = gix_status(&Query::default(), "ws-1", &canon, 2)
            .unwrap()
            .unwrap();
        let git_dirty = status_with_git(&Query::default(), "ws-1", &canon, 2).unwrap();
        assert_eq!(gix_dirty, git_dirty);
        assert!(
            gix_dirty
                .files
                .iter()
                .any(|file| file.path == "win.crlf" && file.worktree == 'M')
        );

        let params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "win.crlf".into(),
            orig_path: None,
            staged: false,
        };
        let gix_diff_result = gix_diff(&Query::default(), "ws-1", &canon, 2, &params)
            .unwrap()
            .expect("gix unstaged diff");
        let git_diff_result =
            diff_with_git(&Query::default(), "ws-1", &canon, 2, params.clone()).unwrap();
        assert_eq!(gix_diff_result, git_diff_result);
        assert!(gix_diff_result.text.contains("+three"));

        run_git(&path, &["add", "win.crlf"]);
        let gix_staged_status = gix_status(&Query::default(), "ws-1", &canon, 3)
            .unwrap()
            .unwrap();
        let git_staged_status = status_with_git(&Query::default(), "ws-1", &canon, 3).unwrap();
        assert_eq!(gix_staged_status, git_staged_status);
        let staged_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "win.crlf".into(),
            orig_path: None,
            staged: true,
        };
        let gix_staged_diff = gix_diff(&Query::default(), "ws-1", &canon, 3, &staged_params)
            .unwrap()
            .expect("gix staged diff");
        let git_staged_diff =
            diff_with_git(&Query::default(), "ws-1", &canon, 3, staged_params).unwrap();
        assert_eq!(gix_staged_diff, git_staged_diff);
        assert!(gix_staged_diff.text.contains("+three"));
    }

    #[test]
    fn gix_status_and_diff_match_git_cli_for_filter_lfs_pointer() {
        let (_dir, path) = temp_repo();
        let canon = canonical(&path);
        std::fs::write(
            path.join(".gitattributes"),
            "*.bin filter=lfs diff=lfs merge=lfs -text\n",
        )
        .unwrap();
        // Neutralize any system-level `filter.lfs.*` commands so the test does
        // not depend on git-lfs being installed or executable.
        for key in [
            "filter.lfs.clean",
            "filter.lfs.smudge",
            "filter.lfs.process",
        ] {
            run_git(&path, &["config", key, ""]);
        }
        run_git(&path, &["config", "filter.lfs.required", "false"]);
        let pointer = |oid: &str| {
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize 3\n")
        };
        let first = pointer(&"a".repeat(64));
        let second = pointer(&"b".repeat(64));
        std::fs::write(path.join("asset.bin"), &first).unwrap();
        run_git(&path, &["add", "."]);
        run_git(&path, &["commit", "-qm", "lfs pointer"]);

        // Gix cannot execute a driver whose configured command is empty, so
        // status may fall back to system Git; either driver must produce the
        // same public result.
        let gix_clean = gix_status(&Query::default(), "ws-1", &canon, 1);
        let public_clean = status("ws-1", &canon, 1).unwrap();
        let git_clean = status_with_git(&Query::default(), "ws-1", &canon, 1).unwrap();
        assert_eq!(public_clean, git_clean);
        assert!(public_clean.files.is_empty(), "{:?}", public_clean.files);
        if let Ok(Some(gix_clean)) = gix_clean {
            assert_eq!(gix_clean, git_clean);
        }

        std::fs::write(path.join("asset.bin"), &second).unwrap();
        let gix_dirty = gix_status(&Query::default(), "ws-1", &canon, 2);
        let public_dirty = status("ws-1", &canon, 2).unwrap();
        let git_dirty = status_with_git(&Query::default(), "ws-1", &canon, 2).unwrap();
        assert_eq!(public_dirty, git_dirty);
        assert!(
            public_dirty
                .files
                .iter()
                .any(|file| file.path == "asset.bin" && file.worktree == 'M')
        );
        if let Ok(Some(gix_dirty)) = gix_dirty {
            assert_eq!(gix_dirty, git_dirty);
        }

        let params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "asset.bin".into(),
            orig_path: None,
            staged: false,
        };
        let gix_diff_result = gix_diff(&Query::default(), "ws-1", &canon, 2, &params)
            .unwrap()
            .expect("gix lfs diff");
        let git_diff_result =
            diff_with_git(&Query::default(), "ws-1", &canon, 2, params.clone()).unwrap();
        assert_eq!(gix_diff_result, git_diff_result);
        assert_eq!(diff("ws-1", &canon, 2, params).unwrap(), git_diff_result);
        assert!(
            gix_diff_result
                .text
                .contains(&format!("+oid sha256:{}", "b".repeat(64)))
        );

        run_git(&path, &["add", "asset.bin"]);
        let staged_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "asset.bin".into(),
            orig_path: None,
            staged: true,
        };
        let gix_staged = gix_diff(&Query::default(), "ws-1", &canon, 3, &staged_params)
            .unwrap()
            .expect("gix lfs staged diff");
        let git_staged =
            diff_with_git(&Query::default(), "ws-1", &canon, 3, staged_params).unwrap();
        assert_eq!(gix_staged, git_staged);
        assert!(
            gix_staged
                .text
                .contains(&format!("+oid sha256:{}", "b".repeat(64)))
        );
    }

    #[test]
    fn gix_status_and_diff_match_git_cli_for_submodule_gitlink() {
        let dir = tempfile::tempdir().unwrap();
        let super_repo = dir.path().join("super");
        let mod_dir = super_repo.join("mod");
        // Build the gitlink with plumbing so the test does not depend on
        // `git submodule add` or protocol helper processes.
        init_repo(&mod_dir, "main");
        std::fs::write(mod_dir.join("s.txt"), "sub\n").unwrap();
        run_git(&mod_dir, &["add", "s.txt"]);
        run_git(&mod_dir, &["commit", "-qm", "sub initial"]);
        let sub_head = git_output(&mod_dir, &["rev-parse", "HEAD"]);

        init_repo(&super_repo, "main");
        std::fs::write(
            super_repo.join(".gitmodules"),
            "[submodule \"mod\"]\n\tpath = mod\n\turl = ../mod\n",
        )
        .unwrap();
        run_git(&super_repo, &["add", ".gitmodules"]);
        run_git(
            &super_repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sub_head},mod"),
            ],
        );
        run_git(&super_repo, &["commit", "-qm", "add submodule"]);
        let canon = canonical(&super_repo);

        let gix_clean = gix_status(&Query::default(), "ws-1", &canon, 1)
            .unwrap()
            .unwrap();
        let git_clean = status_with_git(&Query::default(), "ws-1", &canon, 1).unwrap();
        assert_eq!(gix_clean, git_clean);
        assert!(gix_clean.files.is_empty(), "{:?}", gix_clean.files);

        std::fs::write(mod_dir.join("s.txt"), "sub\ndirty\n").unwrap();
        let gix_dirty = gix_status(&Query::default(), "ws-1", &canon, 2)
            .unwrap()
            .unwrap();
        let git_dirty = status_with_git(&Query::default(), "ws-1", &canon, 2).unwrap();
        assert_eq!(gix_dirty, git_dirty);
        assert!(
            gix_dirty
                .files
                .iter()
                .any(|file| file.path == "mod" && file.worktree == 'M')
        );

        run_git(
            &mod_dir,
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=Test",
                "commit",
                "-qam",
                "sub second",
            ],
        );
        let gix_moved = gix_status(&Query::default(), "ws-1", &canon, 3)
            .unwrap()
            .unwrap();
        let git_moved = status_with_git(&Query::default(), "ws-1", &canon, 3).unwrap();
        assert_eq!(gix_moved, git_moved);

        let unstaged_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "mod".into(),
            orig_path: None,
            staged: false,
        };
        assert_gix_diff_matches_git(
            gix_diff(&Query::default(), "ws-1", &canon, 3, &unstaged_params),
            diff_with_git(
                &Query::default(),
                "ws-1",
                &canon,
                3,
                unstaged_params.clone(),
            ),
        );
        let public_error = diff("ws-1", &canon, 3, unstaged_params.clone()).unwrap_err();
        let git_error =
            diff_with_git(&Query::default(), "ws-1", &canon, 3, unstaged_params).unwrap_err();
        assert_eq!(public_error.code, git_error.code);

        run_git(&super_repo, &["add", "mod"]);
        let gix_staged = gix_status(&Query::default(), "ws-1", &canon, 4)
            .unwrap()
            .unwrap();
        let git_staged = status_with_git(&Query::default(), "ws-1", &canon, 4).unwrap();
        assert_eq!(gix_staged, git_staged);

        let staged_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "mod".into(),
            orig_path: None,
            staged: true,
        };
        assert_gix_diff_matches_git(
            gix_diff(&Query::default(), "ws-1", &canon, 4, &staged_params),
            diff_with_git(&Query::default(), "ws-1", &canon, 4, staged_params),
        );
    }

    #[test]
    fn gix_queries_match_git_cli_for_unborn_and_detached_head() {
        // Unborn repository: HEAD names a branch that has no commits yet.
        let unborn_dir = tempfile::tempdir().unwrap();
        let unborn = canonical(unborn_dir.path());
        init_repo(&unborn, "main");
        std::fs::write(unborn.join("new.txt"), "new\n").unwrap();

        let gix_unborn = gix_status(&Query::default(), "ws-1", &unborn, 1)
            .unwrap()
            .unwrap();
        let git_unborn = status_with_git(&Query::default(), "ws-1", &unborn, 1).unwrap();
        assert_eq!(gix_unborn, git_unborn);
        assert_eq!(gix_unborn.branch, "main");
        assert!(
            gix_unborn
                .files
                .iter()
                .any(|file| file.path == "new.txt" && file.kind == "untracked")
        );

        let untracked_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "new.txt".into(),
            orig_path: None,
            staged: false,
        };
        assert_eq!(
            gix_diff(&Query::default(), "ws-1", &unborn, 1, &untracked_params)
                .unwrap()
                .expect("gix unborn untracked diff"),
            diff_with_git(&Query::default(), "ws-1", &unborn, 1, untracked_params).unwrap()
        );

        run_git(&unborn, &["add", "new.txt"]);
        let gix_unborn_staged = gix_status(&Query::default(), "ws-1", &unborn, 2)
            .unwrap()
            .unwrap();
        let git_unborn_staged = status_with_git(&Query::default(), "ws-1", &unborn, 2).unwrap();
        assert_eq!(gix_unborn_staged, git_unborn_staged);
        assert!(
            gix_unborn_staged
                .files
                .iter()
                .any(|file| file.path == "new.txt" && file.index == 'A')
        );

        let staged_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "new.txt".into(),
            orig_path: None,
            staged: true,
        };
        assert_eq!(
            gix_diff(&Query::default(), "ws-1", &unborn, 2, &staged_params)
                .unwrap()
                .expect("gix unborn staged diff"),
            diff_with_git(&Query::default(), "ws-1", &unborn, 2, staged_params).unwrap()
        );

        let log_params = GitLogParams {
            offset: 0,
            workspace_id: "ws-1".into(),
            limit: 5,
        };
        let gix_log_error =
            gix_log(&Query::default(), "ws-1", &unborn, 2, &log_params).unwrap_err();
        let git_log_error =
            log_with_git(&Query::default(), "ws-1", &unborn, 2, log_params.clone()).unwrap_err();
        assert_eq!(gix_log_error.code, git_log_error.code);
        let public_log_error = log("ws-1", &unborn, 2, log_params).unwrap_err();
        assert_eq!(public_log_error.code, git_log_error.code);

        assert_eq!(
            gix_branches(&Query::default(), "ws-1", &unborn, 2)
                .unwrap()
                .unwrap(),
            branches_with_git(&Query::default(), "ws-1", &unborn, 2).unwrap()
        );

        // Detached HEAD at an earlier commit.
        let (_dir, detached) = temp_repo();
        let first = git_output(&detached, &["rev-parse", "HEAD"]);
        std::fs::write(detached.join("tracked.txt"), "one\ntwo\n").unwrap();
        run_git(&detached, &["add", "tracked.txt"]);
        run_git_dated(
            &detached,
            &["commit", "-m", "second"],
            "2030-04-01T00:00:00+0000",
        );
        run_git(&detached, &["checkout", "-q", "--detach", &first]);
        let detached = canonical(&detached);
        std::fs::write(detached.join("tracked.txt"), "one\ndetached\n").unwrap();

        let gix_detached = gix_status(&Query::default(), "ws-1", &detached, 5)
            .unwrap()
            .unwrap();
        let git_detached = status_with_git(&Query::default(), "ws-1", &detached, 5).unwrap();
        assert_eq!(gix_detached, git_detached);
        assert_eq!(gix_detached.branch, "(detached)");

        let detached_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "tracked.txt".into(),
            orig_path: None,
            staged: false,
        };
        assert_eq!(
            gix_diff(&Query::default(), "ws-1", &detached, 5, &detached_params)
                .unwrap()
                .expect("gix detached diff"),
            diff_with_git(&Query::default(), "ws-1", &detached, 5, detached_params).unwrap()
        );

        let detached_log_params = GitLogParams {
            offset: 0,
            workspace_id: "ws-1".into(),
            limit: 5,
        };
        let gix_detached_log = gix_log(
            &Query::default(),
            "ws-1",
            &detached,
            5,
            &detached_log_params,
        )
        .unwrap()
        .expect("gix detached log");
        let git_detached_log =
            log_with_git(&Query::default(), "ws-1", &detached, 5, detached_log_params).unwrap();
        assert_eq!(gix_detached_log, git_detached_log);
        assert_eq!(gix_detached_log.commits.len(), 1);
        assert_eq!(gix_detached_log.commits[0].subject, "initial");

        assert_eq!(
            gix_branches(&Query::default(), "ws-1", &detached, 5)
                .unwrap()
                .unwrap(),
            branches_with_git(&Query::default(), "ws-1", &detached, 5).unwrap()
        );
    }

    #[test]
    fn gix_queries_match_git_cli_in_linked_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("main");
        init_repo(&main, "main");
        std::fs::write(main.join("tracked.txt"), "one\n").unwrap();
        run_git(&main, &["add", "tracked.txt"]);
        run_git(&main, &["commit", "-qm", "initial"]);

        let linked_path = dir.path().join("linked");
        run_git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "topic",
                linked_path.to_str().unwrap(),
                "main",
            ],
        );
        let linked = canonical(&linked_path);
        std::fs::write(linked.join("tracked.txt"), "one\nlinked\n").unwrap();
        std::fs::write(linked.join("new.txt"), "new\n").unwrap();

        let gix_status_result = gix_status(&Query::default(), "ws-1", &linked, 7)
            .unwrap()
            .unwrap();
        let git_status_result = status_with_git(&Query::default(), "ws-1", &linked, 7).unwrap();
        assert_eq!(gix_status_result, git_status_result);
        assert!(
            gix_status_result
                .files
                .iter()
                .any(|file| file.path == "tracked.txt" && file.worktree == 'M')
        );
        assert!(
            gix_status_result
                .files
                .iter()
                .any(|file| file.path == "new.txt" && file.kind == "untracked")
        );

        let params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "tracked.txt".into(),
            orig_path: None,
            staged: false,
        };
        assert_eq!(
            gix_diff(&Query::default(), "ws-1", &linked, 7, &params)
                .unwrap()
                .expect("gix linked worktree diff"),
            diff_with_git(&Query::default(), "ws-1", &linked, 7, params).unwrap()
        );

        let log_params = GitLogParams {
            offset: 0,
            workspace_id: "ws-1".into(),
            limit: 5,
        };
        assert_eq!(
            gix_log(&Query::default(), "ws-1", &linked, 7, &log_params)
                .unwrap()
                .unwrap(),
            log_with_git(&Query::default(), "ws-1", &linked, 7, log_params).unwrap()
        );

        let gix_branches_result = gix_branches(&Query::default(), "ws-1", &linked, 7)
            .unwrap()
            .unwrap();
        let git_branches_result = branches_with_git(&Query::default(), "ws-1", &linked, 7).unwrap();
        assert_eq!(gix_branches_result, git_branches_result);
        let current = gix_branches_result
            .branches
            .iter()
            .find(|branch| branch.current)
            .expect("current linked worktree branch");
        assert_eq!(current.name, "topic");
    }

    #[test]
    fn gix_queries_match_git_cli_for_special_paths() {
        let (_dir, path) = temp_repo();
        let nested = path.join("nested/deep");
        let spaced = path.join("dir with space");
        let unicode_dir = path.join("目录");
        let sub_workspace = path.join("sub dir/工作");
        for directory in [&nested, &spaced, &unicode_dir, &sub_workspace] {
            std::fs::create_dir_all(directory).unwrap();
        }
        std::fs::write(
            spaced.join("file name.txt"),
            "one\ntwo\nthree\nfour\nfive\n",
        )
        .unwrap();
        std::fs::write(unicode_dir.join("文件 名.txt"), "one\ntwo\n").unwrap();
        std::fs::write(nested.join("a&b+c#d.txt"), "one\ntwo\n").unwrap();
        std::fs::write(path.join("-dash.txt"), "one\ntwo\n").unwrap();
        std::fs::write(sub_workspace.join("inside 文件.txt"), "inside\n").unwrap();
        run_git(&path, &["add", "-A"]);
        run_git(&path, &["commit", "-qm", "special paths"]);
        let canon = canonical(&path);

        let tracked_paths = [
            "dir with space/file name.txt",
            "目录/文件 名.txt",
            "nested/deep/a&b+c#d.txt",
            "-dash.txt",
        ];
        for relative in tracked_paths {
            let file = path.join(relative);
            let mut content = std::fs::read_to_string(&file).unwrap();
            content.push_str("extra\n");
            std::fs::write(&file, content).unwrap();
        }
        std::fs::write(unicode_dir.join("新 文件.txt"), "untracked\n").unwrap();

        let gix_status_result = gix_status(&Query::default(), "ws-1", &canon, 1)
            .unwrap()
            .unwrap();
        let git_status_result = status_with_git(&Query::default(), "ws-1", &canon, 1).unwrap();
        assert_eq!(gix_status_result, git_status_result);

        for relative in [
            "dir with space/file name.txt",
            "目录/文件 名.txt",
            "nested/deep/a&b+c#d.txt",
        ] {
            let params = GitDiffParams {
                workspace_id: "ws-1".into(),
                path: relative.into(),
                orig_path: None,
                staged: false,
            };
            assert_eq!(
                gix_diff(&Query::default(), "ws-1", &canon, 1, &params)
                    .unwrap()
                    .expect("gix special path diff"),
                diff_with_git(&Query::default(), "ws-1", &canon, 1, params).unwrap()
            );
        }

        let dash_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "-dash.txt".into(),
            orig_path: None,
            staged: false,
        };
        assert_eq!(
            diff("ws-1", &canon, 1, dash_params.clone())
                .unwrap_err()
                .code,
            ErrorCode::InvalidParams
        );
        assert_eq!(
            diff_with_git(&Query::default(), "ws-1", &canon, 1, dash_params)
                .unwrap_err()
                .code,
            ErrorCode::InvalidParams
        );

        run_git(&path, &["add", "-A"]);
        run_git(&path, &["commit", "-qm", "special edits"]);
        run_git(
            &path,
            &[
                "mv",
                "dir with space/file name.txt",
                "目录/renamed 文件.txt",
            ],
        );
        let gix_rename_status = gix_status(&Query::default(), "ws-1", &canon, 2)
            .unwrap()
            .unwrap();
        let git_rename_status = status_with_git(&Query::default(), "ws-1", &canon, 2).unwrap();
        assert_eq!(gix_rename_status, git_rename_status);
        assert!(gix_rename_status.files.iter().any(|file| {
            file.path == "目录/renamed 文件.txt"
                && file.orig_path.as_deref() == Some("dir with space/file name.txt")
        }));

        let rename_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "目录/renamed 文件.txt".into(),
            orig_path: Some("dir with space/file name.txt".into()),
            staged: true,
        };
        assert_eq!(
            gix_diff(&Query::default(), "ws-1", &canon, 2, &rename_params)
                .unwrap()
                .expect("gix special rename diff"),
            diff_with_git(&Query::default(), "ws-1", &canon, 2, rename_params).unwrap()
        );

        // Workspace below the repository root with a space and non-ASCII name.
        let sub = canonical(&sub_workspace);
        std::fs::write(sub.join("inside 文件.txt"), "inside\nchanged\n").unwrap();
        std::fs::write(sub.join("new 文件.txt"), "new\n").unwrap();
        let gix_sub_status = gix_status(&Query::default(), "ws-sub", &sub, 3)
            .unwrap()
            .unwrap();
        let git_sub_status = status_with_git(&Query::default(), "ws-sub", &sub, 3).unwrap();
        assert_eq!(gix_sub_status, git_sub_status);
        assert!(
            gix_sub_status
                .files
                .iter()
                .any(|file| file.path == "inside 文件.txt")
        );

        let sub_params = GitDiffParams {
            workspace_id: "ws-sub".into(),
            path: "inside 文件.txt".into(),
            orig_path: None,
            staged: false,
        };
        assert_eq!(
            gix_diff(&Query::default(), "ws-sub", &sub, 3, &sub_params)
                .unwrap()
                .expect("gix special subdirectory diff"),
            diff_with_git(&Query::default(), "ws-sub", &sub, 3, sub_params).unwrap()
        );
    }

    #[test]
    fn gix_log_matches_git_cli_for_equal_timestamp_merges() {
        let (_dir, path) = temp_repo();
        let tree = git_output(&path, &["rev-parse", "HEAD^{tree}"]);
        let base = git_output(&path, &["rev-parse", "HEAD"]);
        let date = "2030-06-01T12:00:00+0000";
        let a = commit_tree(&path, &tree, &[&base], "A", date);
        let b = commit_tree(&path, &tree, &[&base], "B", date);
        let c = commit_tree(&path, &tree, &[&base], "C", date);
        let d = commit_tree(&path, &tree, &[&base], "D", date);
        let e = commit_tree(&path, &tree, &[&base], "E", date);
        let merge = commit_tree(&path, &tree, &[&a, &b, &c, &d, &e], "M", date);
        let branch = git_output(&path, &["symbolic-ref", "--short", "HEAD"]);
        run_git(
            &path,
            &["update-ref", &format!("refs/heads/{branch}"), &merge],
        );

        let params = GitLogParams {
            offset: 0,
            workspace_id: "ws-1".into(),
            limit: 10,
        };
        let gix_result = gix_log(&Query::default(), "ws-1", &path, 1, &params)
            .unwrap()
            .expect("gix equal timestamp log");
        let git_result = log_with_git(&Query::default(), "ws-1", &path, 1, params).unwrap();
        assert_eq!(gix_result, git_result);
        let subjects: Vec<&str> = gix_result
            .commits
            .iter()
            .map(|commit| commit.subject.as_str())
            .collect();
        assert_eq!(subjects, ["M", "A", "B", "C", "D", "E", "initial"]);

        // Mixed timestamps with a tie: newest commit timestamp first and
        // insertion order for equal timestamps.
        let d = commit_tree(&path, &tree, &[&base], "D", "2032-01-01T00:00:00+0000");
        let e = commit_tree(&path, &tree, &[&base], "E", "2031-01-01T00:00:00+0000");
        let f = commit_tree(&path, &tree, &[&base], "F", "2032-01-01T00:00:00+0000");
        let merge2 = commit_tree(
            &path,
            &tree,
            &[&d, &e, &f],
            "M2",
            "2033-01-01T00:00:00+0000",
        );
        run_git(
            &path,
            &["update-ref", &format!("refs/heads/{branch}"), &merge2],
        );
        let params = GitLogParams {
            offset: 0,
            workspace_id: "ws-1".into(),
            limit: 10,
        };
        let gix_result = gix_log(&Query::default(), "ws-1", &path, 2, &params)
            .unwrap()
            .expect("gix mixed timestamp log");
        let git_result = log_with_git(&Query::default(), "ws-1", &path, 2, params).unwrap();
        assert_eq!(gix_result, git_result);
        let subjects: Vec<&str> = gix_result
            .commits
            .iter()
            .map(|commit| commit.subject.as_str())
            .collect();
        assert_eq!(subjects, ["M2", "D", "F", "E", "initial"]);
    }

    #[test]
    fn gix_log_limit_boundaries_match_git_cli() {
        let (_dir, path) = temp_repo();
        create_linear_history(&path, 105);
        let canon = canonical(&path);

        let page = GitLogParams {
            workspace_id: "ws-1".into(),
            offset: 100,
            limit: 50,
        };
        let tail = log_with_git(&Query::default(), "ws-1", &canon, 9, page.clone()).unwrap();
        assert_eq!(tail.commits.len(), 5);
        assert_eq!(tail.commits[0].subject, "commit 4");
        assert_eq!(
            gix_log(&Query::default(), "ws-1", &canon, 9, &page).unwrap().unwrap(),
            tail
        );

        for (limit, expected) in [
            (1u32, 1usize),
            (5, 5),
            (99, 99),
            (100, 100),
            (101, 100),
            (1000, 100),
            (u32::MAX, 100),
        ] {
            let params = GitLogParams {
                offset: 0,
                workspace_id: "ws-1".into(),
                limit,
            };
            let gix_result = gix_log(&Query::default(), "ws-1", &canon, 9, &params)
                .unwrap()
                .expect("gix limited log");
            let git_result =
                log_with_git(&Query::default(), "ws-1", &canon, 9, params.clone()).unwrap();
            assert_eq!(gix_result, git_result, "limit {limit}");
            assert_eq!(gix_result.commits.len(), expected, "limit {limit}");
            assert_eq!(
                gix_result.commits[0].subject,
                format!("commit {}", 104),
                "limit {limit}"
            );
            assert_eq!(
                log("ws-1", &canon, 9, params).unwrap(),
                gix_result,
                "public log limit {limit}"
            );
        }

        let zero = log(
            "ws-1",
            &canon,
            9,
            GitLogParams {
                offset: 0,
                workspace_id: "ws-1".into(),
                limit: 0,
            },
        )
        .unwrap_err();
        assert_eq!(zero.code, ErrorCode::InvalidParams);
    }

    #[test]
    fn gix_queries_match_git_cli_on_invalid_repositories() {
        // A bare repository has no work tree: status reports not-a-repository
        // while the query entry points fail with NotARepository.
        let dir = tempfile::tempdir().unwrap();
        run_git(dir.path(), &["init", "--bare", "-q", "bare.git"]);
        let bare = canonical(&dir.path().join("bare.git"));
        let gix_bare = gix_status(&Query::default(), "ws-1", &bare, 1).unwrap();
        assert!(gix_bare.is_none());
        let public_status = status("ws-1", &bare, 1).unwrap();
        let git_status = status_with_git(&Query::default(), "ws-1", &bare, 1).unwrap();
        assert_eq!(public_status, git_status);
        assert!(!public_status.is_repo);

        let diff_params = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "a.txt".into(),
            orig_path: None,
            staged: false,
        };
        let log_params = GitLogParams {
            offset: 0,
            workspace_id: "ws-1".into(),
            limit: 5,
        };
        assert_eq!(
            diff("ws-1", &bare, 1, diff_params.clone())
                .unwrap_err()
                .code,
            diff_with_git(&Query::default(), "ws-1", &bare, 1, diff_params)
                .unwrap_err()
                .code
        );
        assert_eq!(
            log("ws-1", &bare, 1, log_params.clone()).unwrap_err().code,
            log_with_git(&Query::default(), "ws-1", &bare, 1, log_params)
                .unwrap_err()
                .code
        );
        assert_eq!(
            Query::default()
                .branches("ws-1", &bare, 1)
                .unwrap_err()
                .code,
            branches_with_git(&Query::default(), "ws-1", &bare, 1)
                .unwrap_err()
                .code
        );
        assert_eq!(
            Query::default()
                .branches("ws-1", &bare, 1)
                .unwrap_err()
                .code,
            ErrorCode::NotARepository
        );

        // A `.git` file that does not point at a repository.
        let broken_dir = tempfile::tempdir().unwrap();
        let broken = broken_dir.path().join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join(".git"), "gitdir: does-not-exist\n").unwrap();
        let broken = canonical(&broken);
        let gix_broken = gix_status(&Query::default(), "ws-1", &broken, 1);
        let public_status = status("ws-1", &broken, 1);
        let git_status = status_with_git(&Query::default(), "ws-1", &broken, 1);
        match (gix_broken, public_status, git_status) {
            (Ok(None), Ok(public), Ok(git)) => {
                assert!(!public.is_repo);
                assert_eq!(public, git);
            }
            (Err(_), Err(public), Err(git)) => assert_eq!(public.code, git.code),
            (gix, public, git) => {
                panic!("invalid repo status mismatch: gix={gix:?} public={public:?} git={git:?}")
            }
        }
        let broken_diff = GitDiffParams {
            workspace_id: "ws-1".into(),
            path: "a.txt".into(),
            orig_path: None,
            staged: false,
        };
        assert_eq!(
            diff("ws-1", &broken, 1, broken_diff.clone())
                .unwrap_err()
                .code,
            diff_with_git(&Query::default(), "ws-1", &broken, 1, broken_diff)
                .unwrap_err()
                .code
        );
        let broken_log = GitLogParams {
            offset: 0,
            workspace_id: "ws-1".into(),
            limit: 5,
        };
        assert_eq!(
            log("ws-1", &broken, 1, broken_log.clone())
                .unwrap_err()
                .code,
            log_with_git(&Query::default(), "ws-1", &broken, 1, broken_log)
                .unwrap_err()
                .code
        );
        assert_eq!(
            Query::default()
                .branches("ws-1", &broken, 1)
                .unwrap_err()
                .code,
            branches_with_git(&Query::default(), "ws-1", &broken, 1)
                .unwrap_err()
                .code
        );
    }

    #[test]
    fn gix_status_path_matches_cob_git_path_quoting() {
        for path in [
            &b"plain.txt"[..],
            b"dir/file name.txt",
            b"\"leading-quote.txt",
            b"tab\tname.txt",
            b"line\nbreak.txt",
            b"bad\xffname.txt",
        ] {
            let mut output = b"? ".to_vec();
            output.extend_from_slice(path);
            output.push(0);
            let parsed = cob_git::parse_status_bytes(&output, PathBuf::from("."));
            assert_eq!(
                parsed.files[0].path,
                gix_status_path(path),
                "path bytes {path:?}"
            );
        }
    }

    #[test]
    fn gix_status_entry_order_matches_git_cli() {
        let (_dir, path) = temp_repo();
        let canon = canonical(&path);
        std::fs::write(path.join(".gitignore"), "aa-ignored.txt\nignored dir/\n").unwrap();
        std::fs::write(path.join("b.txt"), "b\n").unwrap();
        std::fs::write(path.join("c.txt"), "c\n").unwrap();
        std::fs::write(path.join("old name.txt"), "rename me\n").unwrap();
        run_git(&path, &["add", "."]);
        run_git(&path, &["commit", "-qm", "order fixtures"]);

        std::fs::write(path.join("b.txt"), "b\nchanged\n").unwrap();
        std::fs::write(path.join("c.txt"), "c\nstaged\n").unwrap();
        run_git(&path, &["add", "c.txt"]);
        std::fs::create_dir_all(path.join("ignored dir")).unwrap();
        std::fs::write(path.join("ignored dir/inside.txt"), "ignored\n").unwrap();
        std::fs::write(path.join("aa-ignored.txt"), "ignored\n").unwrap();
        std::fs::write(path.join("0-untracked.txt"), "untracked\n").unwrap();
        run_git(&path, &["mv", "old name.txt", "d renamed.txt"]);

        let gix_result = gix_status(&Query::default(), "ws-1", &canon, 1)
            .unwrap()
            .unwrap();
        let git_result = status_with_git(&Query::default(), "ws-1", &canon, 1).unwrap();
        assert_eq!(gix_result, git_result);
        let paths: Vec<&str> = gix_result
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert_eq!(
            paths,
            ["b.txt", "c.txt", "d renamed.txt", "0-untracked.txt"]
        );
        assert!(
            gix_result
                .ignored
                .iter()
                .any(|entry| entry == "aa-ignored.txt")
        );
        assert!(
            gix_result
                .ignored
                .iter()
                .any(|entry| entry.starts_with("ignored dir"))
        );
    }
}
