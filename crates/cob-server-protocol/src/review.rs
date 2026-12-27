//! Additional repository operations and safe, host-generated hunk edits.
use serde::{Deserialize, Serialize};

pub const METHOD_GIT_REPOSITORY: &str = "git.repository";
pub const METHOD_GIT_ACTION: &str = "git.action";
pub const METHOD_GIT_STASH_SHOW: &str = "git.stash_show";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitRepository {
    pub branches: Vec<crate::GitBranchEntry>,
    pub remotes: Vec<String>,
    pub stashes: Vec<GitStashEntry>,
    pub worktrees: Vec<GitWorktreeEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitStashEntry {
    pub commit: String,
    pub name: String,
    pub date: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitWorktreeEntry {
    pub path: String,
    pub branch: String,
    pub head: String,
    pub locked: bool,
    pub current: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HunkAction {
    Stage,
    Unstage,
    Revert,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictResolution {
    Ours,
    Theirs,
    MarkResolved,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitAction {
    /// Zero-based index into the exact file diff returned by git.diff.
    /// A client cannot supply its own patch to apply on the host.
    Hunk { path: String, revision: String, index: usize, action: HunkAction },
    Fetch,
    Pull,
    Stash { message: String, include_untracked: bool },
    ApplyStash { commit: String, pop: bool },
    DropStash { commit: String },
    Resolve { path: String, resolution: ConflictResolution },
    SetUpstream { branch: String, upstream: String },
    TrackRemote { remote: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitActionParams {
    pub workspace_id: String,
    pub action: GitAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}
