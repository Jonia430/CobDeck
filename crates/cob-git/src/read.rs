//! Read repository status, file sides, branch information, stashes and history.

use super::{
    COMMAND_TIMEOUT, CommitDetail, FileDiff, GitBranch, GitCommit, GitDiff, GitError, GitErrorKind,
    GitHunk, GitOperation, GitRepo, GitStash, GitStatus, check_rel_bytes, decode_status_path,
    decode_text, git_failure, os_path, parse_branches, parse_branches_detailed,
    parse_commit_detail, parse_hunks, parse_log, parse_stash_list, parse_status_bytes_with_prefix,
    pinned_command, wait_with_output_limit,
};
use cob_gitcmd::PathPlatform;
use std::fs;
use std::io::Read;
use std::path::PathBuf;

const EXPANDED_CONTEXT_BUDGET: usize = 2 * 1024 * 1024;

const HISTORY_CONTEXT_LINES: usize = 50_000;

#[derive(Debug)]
pub(super) enum RawSide {
    Missing,
    Data(Vec<u8>),
}

impl GitRepo {
    pub fn status(&self) -> Result<GitStatus, GitError> {
        // `untracked-files=all` is required to see files inside untracked
        // directories (for example node_modules/.hunk). Without it Git
        // collapses the directory to a trailing-slash path, which the view
        // cannot name.
        let root = self.root.to_string_lossy();
        // `-z` gives raw path bytes, but reports them relative to the
        // repository root. `--show-prefix` is the structured way to learn the
        // workspace's place in the repository so the parser can strip it.
        let prefix = self.run_bytes(&["rev-parse", "--show-prefix"])?;
        let prefix = prefix.strip_suffix(b"\n").unwrap_or(&prefix);
        let prefix = prefix.strip_suffix(b"\r").unwrap_or(prefix);
        let output = self.run_command_bytes(&cob_gitcmd::status_raw(&root))?;
        let mut status = parse_status_bytes_with_prefix(&output, self.root.clone(), prefix);
        status.operation = self.operation();
        Ok(status)
    }

    /// Detect an in-progress merge, rebase or cherry-pick from the repository
    /// metadata. Worktrees keep these files in their own git directory.
    pub fn operation(&self) -> GitOperation {
        let git_dir = self
            .run(&["rev-parse", "--absolute-git-dir"])
            .map(|output| PathBuf::from(output.trim()))
            .unwrap_or_else(|_| self.root.join(".git"));
        if git_dir.join("MERGE_HEAD").is_file() {
            GitOperation::Merge
        } else if git_dir.join("rebase-merge").is_dir() || git_dir.join("rebase-apply").is_dir() {
            GitOperation::Rebase
        } else if git_dir.join("CHERRY_PICK_HEAD").is_file() {
            GitOperation::CherryPick
        } else if git_dir.join("REVERT_HEAD").is_file() {
            GitOperation::Revert
        } else {
            GitOperation::None
        }
    }

    pub fn diff(&self, path: &str, staged: bool) -> Result<GitDiff, GitError> {
        let root = self.root.to_string_lossy();
        let raw_path = decode_status_path(path);
        let command = cob_gitcmd::diff_bytes(&root, &raw_path, staged, PathPlatform::host())
            .map_err(|error| GitError::new(error.to_string()))?;
        let bytes = self.run_command_bytes(&command)?;
        let binary = bytes.contains(&0);
        let text = String::from_utf8_lossy(&bytes).to_string();
        Ok(GitDiff {
            path: path.to_string(),
            staged,
            text,
            binary,
            truncated: false,
        })
    }

    pub fn diff_hunks(&self, path: &str, staged: bool) -> Result<Vec<GitHunk>, GitError> {
        let root = self.root.to_string_lossy();
        let raw_path = decode_status_path(path);
        let command = cob_gitcmd::diff_bytes(&root, &raw_path, staged, PathPlatform::host())
            .map_err(|error| GitError::new(error.to_string()))?;
        let output = self.run_command_bytes(&command)?;
        Ok(parse_hunks(path, staged, &String::from_utf8_lossy(&output)))
    }

    /// Whole-file, two-sided diff. Unstaged changes compare the index against
    /// the working tree; staged changes compare HEAD against the index.
    pub fn file_diff(
        &self,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
    ) -> Result<FileDiff, GitError> {
        let raw_path = decode_status_path(path);
        let old_path = orig_path.unwrap_or(path);
        let raw_old_path = decode_status_path(old_path);
        check_rel_bytes(&raw_path)?;
        check_rel_bytes(&raw_old_path)?;
        let (old, new) = if staged {
            (
                self.read_blob(Some("HEAD"), &raw_old_path)?,
                self.read_blob(None, &raw_path)?,
            )
        } else {
            (
                self.read_blob(None, &raw_old_path)?,
                self.read_worktree(&raw_path)?,
            )
        };
        let old_bytes = match old {
            RawSide::Data(bytes) => Some(bytes),
            _ => None,
        };
        let new_bytes = match new {
            RawSide::Data(bytes) => Some(bytes),
            _ => None,
        };
        let mut diff = FileDiff::build(
            path,
            old_path,
            staged,
            old_bytes.as_deref(),
            new_bytes.as_deref(),
            false,
        );
        // `git diff --raw` reports the real modes; the fallback (a new file
        // Git does not track yet) uses the worktree executable bit on POSIX.
        let (old_mode, new_mode) = self.file_modes(&raw_path, staged);
        if let Some(mode) = old_mode {
            diff.old_mode = Some(mode);
        }
        match new_mode {
            Some(mode) => diff.new_mode = Some(mode),
            None if !staged && diff.new_exists => {
                if let Some(mode) = self.worktree_mode(&raw_path) {
                    diff.new_mode = Some(mode);
                }
            }
            None => {}
        }
        Ok(diff)
    }

    /// The old/new file modes for one path from `git diff --raw -z`. Modes of
    /// zero mean the side does not exist and are reported as `None`.
    fn file_modes(&self, path: &[u8], staged: bool) -> (Option<u32>, Option<u32>) {
        let root = self.root.to_string_lossy();
        let Ok(command) = cob_gitcmd::diff_raw_bytes(&root, path, staged, PathPlatform::host())
        else {
            return (None, None);
        };
        match self.run_command_bytes(&command) {
            Ok(output) => parse_raw_modes(&output),
            Err(_) => (None, None),
        }
    }

    /// A new file that Git does not track yet has no raw diff record; on
    /// POSIX the executable bit can still be read from the filesystem.
    fn worktree_mode(&self, path: &[u8]) -> Option<u32> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = fs::symlink_metadata(self.root.join(os_path(path))).ok()?;
            if metadata.file_type().is_symlink() {
                return Some(0o120000);
            }
            Some(if metadata.permissions().mode() & 0o111 != 0 {
                0o100755
            } else {
                0o100644
            })
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Some(0o100644)
        }
    }

    pub(super) fn read_blob(
        &self,
        revision: Option<&str>,
        path: &[u8],
    ) -> Result<RawSide, GitError> {
        let root = self.root.to_string_lossy();
        let command = cob_gitcmd::show_file_bytes(&root, revision, path, PathPlatform::host())
            .map_err(|error| GitError::new(error.to_string()))?;
        match self.run_command_bytes(&command) {
            Ok(bytes) => Ok(RawSide::Data(bytes)),
            Err(error) if blob_side_missing(&error) => Ok(RawSide::Missing),
            Err(error) => Err(error),
        }
    }

    /// Reject a path that resolves outside the working tree. `check_rel` is a
    /// lexical check; a symlinked directory or file inside the repository
    /// would otherwise make `root.join(path)` read or write anywhere.
    pub(super) fn check_escape(&self, path: &[u8]) -> Result<(), GitError> {
        let target = self.root.join(os_path(path));
        // Resolve the deepest existing ancestor: a path that does not exist yet
        // cannot escape, and git will report the missing file itself.
        let mut probe = target.as_path();
        loop {
            match fs::canonicalize(probe) {
                Ok(resolved) => {
                    if !resolved.starts_with(&self.root) {
                        return Err(GitError::new(format!(
                            "unsafe git path: {}",
                            String::from_utf8_lossy(path)
                        )));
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

    pub(super) fn read_worktree(&self, path: &[u8]) -> Result<RawSide, GitError> {
        check_rel_bytes(path)?;
        self.check_escape(path)?;
        let target = self.root.join(os_path(path));
        let metadata = match fs::metadata(&target) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(RawSide::Missing);
            }
            Err(error) => return Err(worktree_read_error(path, error)),
        };
        if metadata.is_dir() {
            return Err(GitError::new(format!(
                "{} is a directory",
                String::from_utf8_lossy(path)
            )));
        }
        let mut file = fs::File::open(&target).map_err(|error| worktree_read_error(path, error))?;
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.read_to_end(&mut bytes)
            .map_err(|error| worktree_read_error(path, error))?;
        Ok(RawSide::Data(bytes))
    }

    pub fn branches(&self) -> Result<Vec<String>, GitError> {
        let root = self.root.to_string_lossy();
        let output = self.run_command(&cob_gitcmd::branch_list(&root))?;
        Ok(parse_branches(&output))
    }

    /// Local, remote and tracking branches with their divergence from the
    /// configured upstream. `%(upstream:track)` produces `[ahead 1, behind 2]`.
    pub fn branches_detailed(&self) -> Result<Vec<GitBranch>, GitError> {
        let output = self.run(&[
            "for-each-ref",
            "--format=%(refname:short)%09%(upstream:short)%09%(upstream:track)%09%(HEAD)",
            "refs/heads",
            "refs/remotes",
        ])?;
        Ok(parse_branches_detailed(&output))
    }

    pub fn stash_list(&self) -> Result<Vec<GitStash>, GitError> {
        let output = self.run(&["stash", "list", "--format=%H%x09%gd%x09%ci%x09%gs"])?;
        Ok(parse_stash_list(&output))
    }

    /// The current `stash@{n}` for `commit`. Stash positions shift whenever an
    /// entry is added or dropped, so the commit is the only stable identity.
    pub(super) fn stash_reference(&self, commit: &str) -> Result<String, GitError> {
        if commit.is_empty() || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(GitError::new("invalid stash id".to_string()));
        }
        let output = self.run(&["stash", "list", "--format=%H%x09%gd"])?;
        output
            .lines()
            .find_map(|line| {
                let (hash, reference) = line.split_once('\t')?;
                (hash == commit).then(|| reference.to_string())
            })
            .ok_or_else(|| GitError::new("the stash entry no longer exists".to_string()))
    }

    /// Unified diff of one stash entry. CobDeck stashes with
    /// `--include-untracked`, so the diff asks for those files too; Git older
    /// than 2.32 does not know the flag and gets the tracked-only diff.
    pub fn stash_diff(&self, commit: &str) -> Result<String, GitError> {
        // `git stash show <commit>` accepts the stash commit itself, so this
        // works even when another stash shifts `stash@{n}` in the meantime.
        let reference = self.stash_reference(commit)?;
        match self.run_expandable_patch(&[
            "stash",
            "show",
            "--patch",
            "--include-untracked",
            "--no-color",
            "--no-ext-diff",
            reference.as_str(),
        ]) {
            Ok(output) => Ok(output),
            Err(error) if error.is_unsupported_stash_option() => self.run_expandable_patch(&[
                "stash",
                "show",
                "--patch",
                "--no-color",
                "--no-ext-diff",
                reference.as_str(),
            ]),
            Err(error) => Err(error),
        }
    }

    pub fn log(&self, limit: usize) -> Result<Vec<GitCommit>, GitError> {
        self.log_page(limit, 0)
    }

    pub fn log_page(&self, limit: usize, offset: u32) -> Result<Vec<GitCommit>, GitError> {
        let root = self.root.to_string_lossy();
        let mut command = cob_gitcmd::log(&root, limit.clamp(1, 100));
        if offset > 0 {
            command = command.literal("--skip").data(offset.to_string());
        }
        let output = self.run_command(&command)?;
        Ok(parse_log(&output))
    }

    /// The index copy of `path`, for the editor's quick diff.
    ///
    /// `None` means the path is not in the index (untracked or ignored), is
    /// binary; the caller shows no marks then.
    pub fn index_text(&self, path: &str) -> Result<Option<String>, GitError> {
        let raw_path = decode_status_path(path);
        match self.read_blob(None, &raw_path)? {
            RawSide::Data(bytes) => Ok(decode_text(&bytes).map(|decoded| {
                let mut text = decoded.lines.join("\n");
                if decoded.ends_with_newline {
                    text.push('\n');
                }
                text
            })),
            RawSide::Missing => Ok(None),
        }
    }

    pub fn show(&self, revision: &str) -> Result<String, GitError> {
        if revision != "HEAD"
            && (revision.len() < 4
                || revision.len() > 40
                || !revision.chars().all(|ch| ch.is_ascii_hexdigit()))
        {
            return Err(GitError::new(format!("invalid revision: {revision}")));
        }
        self.run(&[
            "show",
            "--no-color",
            "--no-ext-diff",
            "--format=fuller",
            "--stat",
            "--patch",
            revision,
        ])
    }

    /// Metadata and patch for one revision, for the GIT panel's commit view.
    pub fn commit_detail(&self, revision: &str) -> Result<CommitDetail, GitError> {
        let root = self.root.to_string_lossy();
        let command = cob_gitcmd::show_commit(&root, revision)
            .map_err(|error| GitError::new(error.to_string()))?;
        let args = command.args();
        let refs: Vec<_> = args.iter().map(String::as_str).collect();
        let output = self.run_expandable_patch(&refs)?;
        Ok(parse_commit_detail(&output))
    }

    /// History and stash views use KIT's own foldable patch. Keep compact
    /// patches available for large commits where the unchanged context alone
    /// would otherwise cause a previously viewable diff to be truncated.
    fn run_expandable_patch(&self, args: &[&str]) -> Result<String, GitError> {
        let mut command = pinned_command(&self.root);
        command
            .arg("-c")
            .arg(format!("diff.context={HISTORY_CONTEXT_LINES}"))
            .args(args);
        let child = command
            .spawn()
            .map_err(|error| GitError::io(format!("git not available: {error}")))?;
        let output = wait_with_output_limit(
            child,
            None,
            COMMAND_TIMEOUT,
            EXPANDED_CONTEXT_BUDGET as u64 + 1,
        )?;
        if !output.status.success() {
            return Err(git_failure(&output));
        }
        if output.stdout.len() > EXPANDED_CONTEXT_BUDGET {
            return self.run(args);
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Old/new modes from the first record of `git diff --raw -z` output.
/// Mode `0` means the side is absent, reported as `None`.
fn parse_raw_modes(output: &[u8]) -> (Option<u32>, Option<u32>) {
    let Some(record) = output.split(|byte| *byte == 0).next() else {
        return (None, None);
    };
    let Some(rest) = record.strip_prefix(b":") else {
        return (None, None);
    };
    let mut fields = rest.split(|byte| *byte == b' ');
    let old = fields
        .next()
        .and_then(parse_git_mode)
        .filter(|mode| *mode != 0);
    let new = fields
        .next()
        .and_then(parse_git_mode)
        .filter(|mode| *mode != 0);
    (old, new)
}

fn parse_git_mode(bytes: &[u8]) -> Option<u32> {
    u32::from_str_radix(std::str::from_utf8(bytes).ok()?, 8).ok()
}

fn worktree_read_error(path: &[u8], error: std::io::Error) -> GitError {
    let message = format!("cannot read {}: {error}", String::from_utf8_lossy(path));
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        GitError::permission_denied(message)
    } else {
        GitError::io(message)
    }
}

/// Whether a failed `git show <spec>` means the requested side is absent.
///
/// An unknown revision is treated as absent because `file_diff` only ever
/// asks for the fixed `HEAD` revision: on a branch without a commit there is
/// no old side. Permission errors are never reported as missing. Git shares
/// exit status 128 for every fatal error and has no structured "path absent
/// from index/tree" signal, so the remaining cases use a narrow text
/// fallback, documented here and used only after the typed kinds are ruled
/// out.
fn blob_side_missing(error: &GitError) -> bool {
    match error.kind() {
        GitErrorKind::PermissionDenied => false,
        GitErrorKind::UnknownRevision => true,
        GitErrorKind::Git => {
            error.message().contains("does not exist")
                || error.message().contains("exists on disk, but not in")
                || error.message().contains("not in the working tree")
        }
        GitErrorKind::NotInIndex => true,
        GitErrorKind::Io => false,
    }
}
