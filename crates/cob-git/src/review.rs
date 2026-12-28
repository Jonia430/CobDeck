//! Host-side operations on the exact content displayed by the diff viewer.
use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};

pub(super) fn review_id(diff: &FileDiff, old: Option<&[u8]>, new: Option<&[u8]>) -> Option<String> {
    if diff.path != diff.old_path || diff.hunks.is_empty() || diff.binary || diff.truncated {
        return None;
    }
    // Re-encoding a mixed-EOL file would silently modify unrelated lines.
    for bytes in [old, new].into_iter().flatten() {
        if bytes.windows(2).any(|w| w == b"\r\n")
            && bytes.iter().enumerate().any(|(i, b)| *b == b'\n' && (i == 0 || bytes[i-1] != b'\r'))
        {
            return None;
        }
    }
    let mut hash = DefaultHasher::new();
    (&diff.path, diff.staged, old, new).hash(&mut hash);
    Some(format!("{:016x}", hash.finish()))
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GitWorktree {
    pub path: String,
    pub branch: String,
    pub head: String,
    pub locked: bool,
    pub current: bool,
}

impl GitRepo {
    fn check_review_path(&self, path: &str) -> Result<Vec<u8>, GitError> {
        let raw = decode_status_path(path);
        check_rel_bytes(&raw)?;
        let mut target = self.root.clone();
        for segment in raw.split(|b| *b == b'/' || (cfg!(windows) && *b == b'\\')) {
            if segment.is_empty() || segment == b"." || segment.eq_ignore_ascii_case(b".git") {
                return Err(GitError::new("invalid review path"));
            }
            target.push(os_path(segment));
            match fs::symlink_metadata(&target) {
                Ok(meta) if meta.file_type().is_symlink() => return Err(GitError::new("cannot edit a symbolic link by hunk")),
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(GitError::io(e.to_string())),
                _ => {}
            }
        }
        self.check_escape(&raw)?;
        Ok(raw)
    }

    pub fn is_unmerged(&self, path: &str) -> Result<bool, GitError> {
        let raw = self.check_review_path(path)?;
        self.run_args_bytes(&[b"ls-files".to_vec(), b"--unmerged".to_vec(), b"-z".to_vec(), b"--".to_vec(), raw])
            .map(|data| !data.is_empty())
    }

    /// Apply a single hunk to the index in the direction implied by the view.
    /// The caller checked review_id against a freshly loaded FileDiff.
    pub fn apply_review_hunk(&self, mut diff: FileDiff, index: usize, discard: bool) -> Result<(), GitError> {
        diff.hunk(index)?;
        if diff.review_id.is_none() || diff.is_comparison || (diff.staged && discard)
            || [diff.old_mode, diff.new_mode].into_iter().flatten().any(|mode| !matches!(mode, 0o100644 | 0o100755))
        {
            return Err(GitError::new("cannot apply this change by hunk"));
        }
        if self.is_unmerged(&diff.path)? {
            return Err(GitError::new("resolve the file conflict first"));
        }
        if discard {
            if !diff.old_exists && diff.hunks.len() != 1 {
                return Err(GitError::new("expected one whole-file hunk"));
            }
            if !diff.new_exists {
                // Let Git restore the correct mode, encoding and checkout filters.
                return self.discard(&[diff.path]);
            }
            return self.revert_worktree_hunk(&diff, index);
        }
        if !diff.old_exists || !diff.new_exists {
            if diff.hunks.len() != 1 {
                return Err(GitError::new("expected one whole-file hunk"));
            }
            return if diff.staged { self.unstage(&[diff.path]) } else { self.stage(&[diff.path]) };
        }
        // git apply interprets its headers relative to the repository, even
        // when invoked in a workspace opened on a subdirectory.
        let prefix = self.run_bytes(&["rev-parse", "--show-prefix"])?;
        let prefix = prefix.strip_suffix(b"\n").unwrap_or(&prefix);
        let prefix = prefix.strip_suffix(b"\r").unwrap_or(prefix);
        if !prefix.is_empty() {
            let mut full = prefix.to_vec();
            full.extend_from_slice(&decode_status_path(&diff.path));
            diff.path = status_path_string(&full);
            diff.old_path.clone_from(&diff.path);
        }
        // Hunk staging must not change the executable bit or turn a normalized
        // LF index into a mixed-CRLF file on Windows.
        if diff.staged {
            diff.old_mode = diff.new_mode;
            diff.old_crlf = diff.new_crlf;
        } else {
            diff.new_mode = diff.old_mode;
            diff.new_crlf = diff.old_crlf;
        }
        // The display model strips BOMs. They are part of line one for git apply.
        let index_bom = if diff.staged { diff.new_bom } else { diff.old_bom };
        if index_bom {
            for row in &mut diff.rows {
                if row.old_line == Some(1) && let Some(text) = &mut row.old_text {
                    text.insert(0, '\u{feff}');
                }
                if row.new_line == Some(1) && let Some(text) = &mut row.new_text {
                    text.insert(0, '\u{feff}');
                }
            }
        }
        self.apply_index_hunk_patch(&diff.patch_for_hunk(index)?, diff.staged)
    }

    pub fn remote_branches(&self) -> Result<Vec<String>, GitError> {
        let output = self.run(&["for-each-ref", "--format=%(refname:strip=2)%09%(symref)", "refs/remotes"])?;
        Ok(output.lines().filter_map(|line| line.strip_suffix('\t').map(String::from)).collect())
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
        if !self.run(&["rev-parse", "--show-prefix"])?.trim_end().is_empty() {
            return Err(GitError::new("open the repository root to create a worktree"));
        }
        let name = self.root.file_name().and_then(|s| s.to_str()).ok_or_else(|| GitError::new("invalid repository name"))?;
        let folder = format!("{name}-{}", branch.replace(['/', '\\'], "-"));
        let path = self.root.with_file_name(&folder);
        if path.try_exists().map_err(|e| GitError::io(e.to_string()))? {
            return Err(GitError::new("worktree folder already exists"));
        }
        self.run(&["worktree", "add", "-b", branch, "--", &format!("../{folder}"), "HEAD"])?;
        Ok(path)
    }
}
