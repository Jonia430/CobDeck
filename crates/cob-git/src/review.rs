//! Host-side operations on the exact content displayed by the diff viewer.
use super::parse::status_path_string;
use super::read::RawSide;
use super::{FileDiff, GitError, GitHunk, GitRepo, check_rel_bytes, decode_status_path, os_path};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};

pub(super) fn review_id(diff: &FileDiff, old: Option<&[u8]>, new: Option<&[u8]>) -> Option<String> {
    if diff.path != diff.old_path || diff.hunks.is_empty() || diff.binary || diff.truncated {
        return None;
    }
    // Re-encoding a mixed-EOL file would silently modify unrelated lines.
    for bytes in [old, new].into_iter().flatten() {
        if bytes.windows(2).any(|w| w == b"\r\n")
            && bytes
                .iter()
                .enumerate()
                .any(|(i, b)| *b == b'\n' && (i == 0 || bytes[i - 1] != b'\r'))
        {
            return None;
        }
    }
    let mut hash = DefaultHasher::new();
    (&diff.path, diff.staged, old, new).hash(&mut hash);
    Some(format!("{:016x}", hash.finish()))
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
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(GitError::new("cannot edit a symbolic link by hunk"));
                }
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(GitError::io(e.to_string()));
                }
                _ => {}
            }
        }
        self.check_escape(&raw)?;
        Ok(raw)
    }

    pub fn is_unmerged(&self, path: &str) -> Result<bool, GitError> {
        let raw = self.check_review_path(path)?;
        self.run_args_bytes(&[
            b"ls-files".to_vec(),
            b"--unmerged".to_vec(),
            b"-z".to_vec(),
            b"--".to_vec(),
            raw,
        ])
        .map(|data| !data.is_empty())
    }

    /// Apply a single hunk to the index in the direction implied by the view.
    /// The caller checked review_id against a freshly loaded FileDiff.
    pub fn apply_review_hunk(
        &self,
        mut diff: FileDiff,
        index: usize,
        discard: bool,
    ) -> Result<(), GitError> {
        diff.hunk(index)?;
        if diff.review_id.is_none()
            || diff.is_comparison
            || (diff.staged && discard)
            || [diff.old_mode, diff.new_mode]
                .into_iter()
                .flatten()
                .any(|mode| !matches!(mode, 0o100644 | 0o100755))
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
            return if diff.staged {
                self.unstage(&[diff.path])
            } else {
                self.stage(&[diff.path])
            };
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
        let index_bom = if diff.staged {
            diff.new_bom
        } else {
            diff.old_bom
        };
        if index_bom {
            for row in &mut diff.rows {
                if row.old_line == Some(1)
                    && let Some(text) = &mut row.old_text
                {
                    text.insert(0, '\u{feff}');
                }
                if row.new_line == Some(1)
                    && let Some(text) = &mut row.new_text
                {
                    text.insert(0, '\u{feff}');
                }
            }
        }
        self.apply_index_hunk_patch(&diff.patch_for_hunk(index)?, diff.staged)
    }

    /// Revert one hunk in the working tree by rewriting the file from the new
    /// side and the hunk's old side. The write is refused if the file changed
    /// since the diff was loaded.
    pub fn revert_worktree_hunk(&self, diff: &FileDiff, hunk_index: usize) -> Result<(), GitError> {
        let raw_path = decode_status_path(&diff.path);
        check_rel_bytes(&raw_path)?;
        self.check_escape(&raw_path)?;
        let current = self.read_worktree(&raw_path)?;
        let matches = match (&current, diff.new_exists) {
            (RawSide::Missing, false) => true,
            (RawSide::Data(bytes), true) => diff.worktree_matches(bytes),
            _ => false,
        };
        if !matches {
            return Err(GitError::new(
                "file changed on disk since the diff was loaded; reopen it",
            ));
        }
        let (bytes, delete) = diff.reverted_worktree_bytes(hunk_index)?;
        let target = self.root.join(os_path(&raw_path));
        if delete {
            match fs::remove_file(&target) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    return Err(GitError::permission_denied(format!(
                        "cannot remove {}: {error}",
                        diff.path
                    )));
                }
                Err(error) => return Err(GitError::io(format!("cannot remove file: {error}"))),
            }
        }
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&target, bytes).map_err(|error| {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                GitError::permission_denied(format!("cannot write {}: {error}", diff.path))
            } else {
                GitError::io(format!("cannot write {}: {error}", diff.path))
            }
        })
    }

    /// Revert one hunk in the index, used for staged changes.
    pub fn revert_index_hunk(&self, diff: &FileDiff, hunk_index: usize) -> Result<(), GitError> {
        // The index may have been staged again after the diff was loaded.
        // `git apply` would reject a mismatched context, but checking here
        // gives the user a reload message instead of a raw apply failure.
        let raw_path = decode_status_path(&diff.path);
        let current = self.read_blob(None, &raw_path)?;
        let stale = match (&current, diff.new_exists) {
            (RawSide::Missing, false) => false,
            (RawSide::Data(bytes), true) => !diff.worktree_matches(bytes),
            _ => true,
        };
        if stale {
            return Err(GitError::new(
                "staged content changed since the diff was loaded; reopen it",
            ));
        }
        let patch = diff.patch_for_hunk(hunk_index)?;
        let root = self.root.to_string_lossy();
        self.run_stdin_command(&cob_gitcmd::apply(&root, true, true), &patch)
            .map(|_| ())
    }

    /// Re-apply a hunk patch to the working tree. This is how the editor undoes
    /// a working-tree hunk revert: the revert wrote the old side directly, so
    /// the forward patch restores the new side.
    pub fn apply_worktree_patch(&self, patch: &str) -> Result<(), GitError> {
        let root = self.root.to_string_lossy();
        self.run_stdin_command(&cob_gitcmd::apply(&root, false, false), patch)
            .map(|_| ())
    }

    /// Re-apply a hunk patch to the index, undoing a staged hunk revert.
    pub fn apply_index_patch(&self, patch: &str) -> Result<(), GitError> {
        self.apply_index_hunk_patch(patch, false)
    }

    /// Apply a one-hunk patch to the index in either direction: forward
    /// stages an unstaged hunk, reverse unstages a staged one. The patch comes
    /// from the `FileDiff`, so its paths and side are the ones it was built
    /// from.
    pub fn apply_index_hunk_patch(&self, patch: &str, reverse: bool) -> Result<(), GitError> {
        let root = self.root.to_string_lossy();
        self.run_stdin_command(&cob_gitcmd::apply(&root, true, reverse), patch)
            .map(|_| ())
    }

    /// Stage (or unstage, for a hunk parsed from a staged diff) one hunk. The
    /// path and side come from the hunk itself, so a hunk cannot be applied to
    /// a different file than the one it was parsed for.
    pub fn stage_hunk(&self, hunk: &GitHunk) -> Result<(), GitError> {
        check_rel_bytes(&hunk.path_bytes())?;
        let patch = hunk.patch();
        let root = self.root.to_string_lossy();
        self.run_stdin_command(&cob_gitcmd::apply(&root, true, hunk.staged()), &patch)
            .map(|_| ())
    }
}
