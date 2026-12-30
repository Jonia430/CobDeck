//! Remote branch tracking and local worktree management.

use super::{GitError, GitRepo, check_branch_name};
use std::path::PathBuf;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GitWorktree {
    pub path: String,
    pub branch: String,
    pub head: String,
    pub locked: bool,
    pub current: bool,
}

impl GitRepo {
    pub fn remote_branches(&self) -> Result<Vec<String>, GitError> {
        let output = self.run(&[
            "for-each-ref",
            "--format=%(refname:strip=2)%09%(symref)",
            "refs/remotes",
        ])?;
        Ok(output
            .lines()
            .filter_map(|line| line.strip_suffix('\t').map(String::from))
            .collect())
    }

    pub fn track_remote(&self, remote: &str) -> Result<(), GitError> {
        check_branch_name(remote)?;
        if !self.remote_branches()?.iter().any(|name| name == remote) {
            return Err(GitError::new("unknown remote branch"));
        }
        self.run(&["switch", "--track", remote]).map(|_| ())
    }

    pub fn worktrees(&self) -> Result<Vec<GitWorktree>, GitError> {
        let output = self.run(&["worktree", "list", "--porcelain", "-z"])?;
        let mut entries = Vec::<GitWorktree>::new();
        let top = self.run(&["rev-parse", "--show-toplevel"])?;
        for field in output.split('\0') {
            if let Some(path) = field.strip_prefix("worktree ") {
                entries.push(GitWorktree {
                    path: path.into(),
                    current: top.trim_end_matches(['\n', '\r']) == path,
                    ..Default::default()
                });
            } else if let Some(entry) = entries.last_mut() {
                if let Some(branch) = field.strip_prefix("branch refs/heads/") {
                    entry.branch = branch.into();
                } else if let Some(head) = field.strip_prefix("HEAD ") {
                    entry.head = head.into();
                } else if field == "locked" || field.starts_with("locked ") {
                    entry.locked = true;
                }
            }
        }
        Ok(entries)
    }

    /// Local UI only. The destination is a new sibling under the repository's
    /// parent. Never accept an arbitrary filesystem destination over RPC.
    pub fn create_worktree(&self, branch: &str) -> Result<PathBuf, GitError> {
        check_branch_name(branch)?;
        if !self
            .run(&["rev-parse", "--show-prefix"])?
            .trim_end()
            .is_empty()
        {
            return Err(GitError::new(
                "open the repository root to create a worktree",
            ));
        }
        let name = self
            .root
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| GitError::new("invalid repository name"))?;
        let folder = format!("{name}-{}", branch.replace(['/', '\\'], "-"));
        let path = self.root.with_file_name(&folder);
        if path.try_exists().map_err(|e| GitError::io(e.to_string()))? {
            return Err(GitError::new("worktree folder already exists"));
        }
        self.run(&[
            "worktree",
            "add",
            "-b",
            branch,
            "--",
            &format!("../{folder}"),
            "HEAD",
        ])?;
        Ok(path)
    }
}
