use super::*;
use cob_git::ConflictSide;
use cob_server_protocol::{ConflictResolution, GitAction, GitRepository, GitStashEntry, GitWorktreeEntry, HunkAction};

pub fn repository(root: &Path) -> Result<GitRepository, CoreError> {
    let repo = open_repo(root)?;
    let branches = repo.branches_detailed().map_err(CoreError::from_git)?.into_iter()
        .map(|b| GitBranchEntry { name: b.name, current: b.current, ahead: b.ahead, behind: b.behind, upstream: b.upstream }).collect();
    let remotes = repo.remote_branches().map_err(CoreError::from_git)?;
    let stashes = repo.stash_list().map_err(CoreError::from_git)?.into_iter()
        .map(|s| GitStashEntry { commit: s.commit, name: s.name, date: s.date }).collect();
    let worktrees = repo.worktrees().map_err(CoreError::from_git)?.into_iter()
        .map(|t| GitWorktreeEntry { path: t.path, branch: t.branch, head: t.head, current: t.current, locked: t.locked }).collect();
    Ok(GitRepository { branches, remotes, stashes, worktrees })
}

pub fn stash_show(workspace_id: &str, root: &Path, generation: u64, commit: &str) -> Result<GitShowResult, CoreError> {
    let repo = open_repo(root)?;
    let stash = repo.stash_list().map_err(CoreError::from_git)?.into_iter().find(|s| s.commit == commit)
        .ok_or_else(|| CoreError::invalid_params("stash no longer exists"))?;
    let (patch, truncated) = truncate_patch(repo.stash_diff(commit).map_err(CoreError::from_git)?);
    Ok(GitShowResult {
        workspace_id: workspace_id.into(), generation, hash: stash.commit,
        author: String::new(), date: stash.date, message: stash.name, patch, truncated,
    })
}

pub fn action(root: &Path, action: GitAction) -> Result<OperationResult, CoreError> {
    let repo = open_repo(root)?;
    match action {
        GitAction::Hunk { path, revision, index, action } => {
            check_gix_path(&cob_git::decode_status_path(&path))?;
            let diff = repo.file_diff(&path, None, action == HunkAction::Unstage).map_err(CoreError::from_git)?;
            if diff.review_id.as_deref() != Some(&revision) {
                return Err(CoreError::new(ErrorCode::Conflict, "File or index changed. Refresh the diff and try again."));
            }
            if index >= diff.hunks.len() {
                return Err(CoreError::invalid_params("invalid hunk number"));
            }
            repo.apply_review_hunk(diff, index, action == HunkAction::Revert)
        }
        GitAction::Fetch => repo.fetch().map(drop),
        GitAction::Pull => repo.pull().map(drop),
        GitAction::Stash { message, include_untracked } => {
            if message.len() > 4096 || message.contains('\0') {
                return Err(CoreError::invalid_params("invalid stash message"));
            }
            repo.stash(&message, include_untracked).map(drop)
        }
        GitAction::ApplyStash { commit, pop } => repo.stash_apply(&commit, pop).map(drop),
        GitAction::DropStash { commit } => repo.stash_drop(&commit),
        GitAction::Resolve { path, resolution } => {
            if !repo.is_unmerged(&path).map_err(CoreError::from_git)? {
                return Err(CoreError::new(ErrorCode::Conflict, "file is no longer conflicted"));
            }
            match resolution {
                ConflictResolution::Ours => repo.resolve_conflict(&path, ConflictSide::Ours),
                ConflictResolution::Theirs => repo.resolve_conflict(&path, ConflictSide::Theirs),
                ConflictResolution::MarkResolved => repo.mark_resolved(&path),
            }
        }
        GitAction::SetUpstream { branch, upstream } => {
            if !repo.remote_branches().map_err(CoreError::from_git)?.contains(&upstream) {
                return Err(CoreError::invalid_params("unknown remote branch"));
            }
            repo.set_upstream(&branch, &upstream)
        }
        GitAction::TrackRemote { remote } => repo.track_remote(&remote),
    }.map_err(CoreError::from_git)?;
    Ok(OperationResult::ok())
}
