//! Git queries run on the workspace host.
//!
//! Repository discovery and working-tree status are computed with `gix`. When
//! `gix` cannot answer (unsupported repository layout, unusual configuration),
//! the same unified result model falls back to the system `git` driver in
//! `cob-git`. Diff, log and branch queries currently use the system driver
//! through `cob-git`; callers always see one model regardless of the driver.

use std::collections::BTreeMap;
use std::path::Path;

use cob_git::{CommitOptions, GitError, GitOperation, GitRepo, GitStatus};
use cob_server_protocol::{
    GitBranchDeleteParams, GitBranchEntry, GitBranchParams, GitBranchesResult, GitCommitEntry,
    GitCommitParams, GitCommitResult, GitDiffParams, GitDiffResult, GitDiscardParams, GitFileEntry,
    GitLogParams, GitLogResult, GitPathsParams, GitPushParams, GitShowParams, GitShowResult,
    GitStatusResult, MAX_PATCH_BYTES, OperationResult,
};
use gix::bstr::{BStr, ByteSlice};

use crate::error::{CoreError, is_not_repository_message};

pub(crate) fn status(
    workspace_id: &str,
    root: &Path,
    generation: u64,
) -> Result<GitStatusResult, CoreError> {
    let error = match gix_status(workspace_id, root, generation) {
        Ok(Some(result)) => return Ok(result),
        Ok(None) => return Ok(not_a_repository(workspace_id, root, generation)),
        Err(error) => error,
    };
    log::debug!(
        "gix status failed for {}: {error}; falling back to system git",
        root.display()
    );
    status_with_git(workspace_id, root, generation)
}

pub(crate) fn diff(
    workspace_id: &str,
    root: &Path,
    generation: u64,
    params: GitDiffParams,
) -> Result<GitDiffResult, CoreError> {
    if params.path.is_empty() {
        return Err(CoreError::invalid_params("diff path is empty"));
    }
    let repo = open_repo(root)?;
    let file_diff = repo
        .file_diff(&params.path, params.orig_path.as_deref(), params.staged)
        .map_err(CoreError::from_git)?;
    let text = cob_git::unified_patch(&file_diff).unwrap_or_default();
    Ok(GitDiffResult {
        workspace_id: workspace_id.to_string(),
        generation,
        path: params.path,
        staged: params.staged,
        text,
        binary: file_diff.binary,
        truncated: file_diff.truncated,
    })
}

pub(crate) fn log(
    workspace_id: &str,
    root: &Path,
    generation: u64,
    params: GitLogParams,
) -> Result<GitLogResult, CoreError> {
    if params.limit == 0 {
        return Err(CoreError::invalid_params("log limit must be at least 1"));
    }
    let repo = open_repo(root)?;
    let commits = repo
        .log(params.limit as usize)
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

pub(crate) fn show(
    workspace_id: &str,
    root: &Path,
    generation: u64,
    params: GitShowParams,
) -> Result<GitShowResult, CoreError> {
    let revision = params.revision.trim();
    if revision.is_empty() {
        return Err(CoreError::invalid_params("revision is empty"));
    }
    let repo = open_repo(root)?;
    let detail = repo.commit_detail(revision).map_err(CoreError::from_git)?;
    let (patch, truncated) = truncate_patch(detail.patch);
    Ok(GitShowResult {
        workspace_id: workspace_id.to_string(),
        generation,
        hash: detail.hash,
        author: detail.author,
        date: detail.date,
        message: detail.message,
        patch,
        truncated,
    })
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

pub(crate) fn branches(
    workspace_id: &str,
    root: &Path,
    generation: u64,
) -> Result<GitBranchesResult, CoreError> {
    let repo = open_repo(root)?;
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

pub(crate) fn stage(root: &Path, params: GitPathsParams) -> Result<OperationResult, CoreError> {
    validate_paths(&params.paths)?;
    let repo = open_repo(root)?;
    if params.all {
        repo.stage_all().map_err(CoreError::from_git)?;
    } else {
        repo.stage(&params.paths).map_err(CoreError::from_git)?;
    }
    Ok(OperationResult::ok())
}

pub(crate) fn unstage(root: &Path, params: GitPathsParams) -> Result<OperationResult, CoreError> {
    validate_paths(&params.paths)?;
    let repo = open_repo(root)?;
    if params.all {
        repo.unstage_all().map_err(CoreError::from_git)?;
    } else {
        repo.unstage(&params.paths).map_err(CoreError::from_git)?;
    }
    Ok(OperationResult::ok())
}

pub(crate) fn discard(root: &Path, params: GitDiscardParams) -> Result<OperationResult, CoreError> {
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

pub(crate) fn commit(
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

pub(crate) fn push(root: &Path, _params: GitPushParams) -> Result<OperationResult, CoreError> {
    let repo = open_repo(root)?;
    repo.push().map_err(CoreError::from_git)?;
    Ok(OperationResult::ok())
}

pub(crate) fn branch_create(
    root: &Path,
    params: GitBranchParams,
) -> Result<OperationResult, CoreError> {
    let repo = open_repo(root)?;
    repo.create_branch(&params.name)
        .map_err(CoreError::from_git)?;
    Ok(OperationResult::ok())
}

pub(crate) fn branch_switch(
    root: &Path,
    params: GitBranchParams,
) -> Result<OperationResult, CoreError> {
    let repo = open_repo(root)?;
    repo.switch_branch(&params.name)
        .map_err(CoreError::from_git)?;
    Ok(OperationResult::ok())
}

pub(crate) fn branch_delete(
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
    workspace_id: &str,
    root: &Path,
    generation: u64,
) -> Result<GitStatusResult, CoreError> {
    let repo = match GitRepo::new(root) {
        Ok(repo) => repo,
        Err(error) if is_not_repository_message(error.message()) => {
            return Ok(not_a_repository(workspace_id, root, generation));
        }
        Err(error) => return Err(CoreError::from_git(error)),
    };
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
    workspace_id: &str,
    root: &Path,
    generation: u64,
) -> Result<Option<GitStatusResult>, CoreError> {
    let repo = match gix::discover(root) {
        Ok(repo) => repo,
        Err(error) if is_not_repository_message(&error.to_string()) => return Ok(None),
        Err(error) => return Err(gix_error(error)),
    };
    let Some(workdir) = repo.workdir() else {
        return Ok(None);
    };
    let workdir = std::fs::canonicalize(workdir).unwrap_or_else(|_| workdir.to_path_buf());
    let root_canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let prefix = prefix_for(&root_canonical, &workdir);

    let head_name = repo.head_name().map_err(gix_error)?;
    let branch = head_name
        .as_ref()
        .map(|name| String::from_utf8_lossy(name.shorten().as_ref()).into_owned())
        .unwrap_or_else(|| "detached".to_string());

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
            ahead = count_commits(&repo, local_id.detach(), tracking_id.detach()).unwrap_or(0);
            behind = count_commits(&repo, tracking_id.detach(), local_id.detach()).unwrap_or(0);
        }
    }

    let mut platform = repo.status(gix::progress::Discard).map_err(gix_error)?;
    platform = platform.untracked_files(gix::status::UntrackedFiles::Files);
    platform.dirwalk_options_mut(|options| {
        options.set_emit_ignored(Some(gix::dir::walk::EmissionMode::CollapseDirectory));
    });
    let iter = platform
        .into_iter(None::<gix::bstr::BString>)
        .map_err(gix_error)?;

    let mut entries: BTreeMap<String, StatusEntry> = BTreeMap::new();
    let mut ignored = Vec::new();
    for item in iter {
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

    let files = entries
        .into_iter()
        .filter_map(|(path, entry)| entry.into_file(path))
        .collect();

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
    let text = String::from_utf8_lossy(path.as_ref());
    let relative = if prefix.is_empty() {
        text.as_ref()
    } else {
        text.strip_prefix(prefix)?
    };
    if relative.is_empty() {
        None
    } else {
        Some(relative.to_string())
    }
}

fn count_commits(
    repo: &gix::Repository,
    tip: gix::ObjectId,
    hidden: gix::ObjectId,
) -> Result<u32, CoreError> {
    let mut count = 0u32;
    let walk = repo
        .rev_walk([tip])
        .with_hidden([hidden])
        .all()
        .map_err(gix_error)?;
    for commit in walk {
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
    fn gix_status_reports_staged_unstaged_untracked_and_ignored() {
        let (_dir, path) = temp_repo();
        std::fs::write(path.join("tracked.txt"), "one\ntwo\n").unwrap();
        std::fs::write(path.join("staged.txt"), "staged\n").unwrap();
        run_git(&path, &["add", "staged.txt"]);
        std::fs::write(path.join("new.txt"), "untracked\n").unwrap();
        std::fs::write(path.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(path.join("ignored.txt"), "ignored\n").unwrap();

        let status = gix_status("ws-1", &path, 7)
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
                workspace_id: "ws-1".into(),
                limit: 5,
            },
        )
        .unwrap();
        assert_eq!(log_result.commits.len(), 1);
        assert_eq!(log_result.commits[0].subject, "initial");

        let branches = branches("ws-1", &path, 4).unwrap();
        assert!(branches.branches.iter().any(|branch| branch.current));

        let error = log(
            "ws-1",
            &path,
            4,
            GitLogParams {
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
        let shown = show(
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

        let empty = show(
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
        let invalid = show(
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
        let status = gix_status("ws-1", &sub, 1).unwrap().unwrap();
        assert!(status.files.iter().any(|file| file.path == "inside.txt"));
        assert!(
            status
                .files
                .iter()
                .all(|file| !file.path.contains("outside"))
        );
        assert!(status.files.iter().all(|file| !file.path.contains("..")));
    }
}
