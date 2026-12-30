//! Workspace-scoped Git status and mutations.
//!
//! All commands are argv-based, run with a pinned environment, and pass paths
//! after `--`. Commit messages and pathspecs go through stdin where possible.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use cob_gitcmd::{GitCommand, PathPlatform};

mod patch;
pub use patch::{GitHunk, parse_hunks, unified_patch, full_context_patch};
mod worktrees;
pub use worktrees::{GitWorktree};
mod read;
mod diff;
pub use diff::{DiffHunk, DiffRow, DiffRowKind, FileDiff, ChangeKind, LineChange, changed_lines};
mod review;

/// A hook, editor or network operation must never block the UI forever.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);

/// Conservative per-invocation argv budget. Windows `CreateProcess` rejects a
/// command line over 32,767 UTF-16 units; staging a large selection as one
/// `git add -A -- <paths>` otherwise fails with "filename or extension is too
/// long". Byte length overestimates non-ASCII paths in UTF-16 units, which is
/// the safe direction.
const ARGV_BATCH_BYTES: usize = 24_000;

/// Spawn Git without flashing a console window behind the GUI app on Windows.
fn git_command() -> Command {
    let command = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = command;
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    {
        command
    }
}

/// A Git invocation with the environment pinned: no pager, no terminal
/// prompt, no editor, and literal pathspecs. Every command goes through this
/// so a hook or `git commit --amend` can never wait for an editor.
fn pinned_command(root: &Path) -> Command {
    let mut command = git_command();
    command
        .arg("-C")
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("GIT_PAGER", "cat")
        .env("GIT_MERGE_AUTOEDIT", "no")
        .env("GIT_EDITOR", "true")
        .env("GIT_LITERAL_PATHSPECS", "1");
    command
}

/// Wait for `child` while draining both pipes, killing it at `timeout`.
/// Draining on separate threads keeps a large diff from filling a pipe and
/// deadlocking before the deadline.
fn wait_with_timeout(
    child: std::process::Child,
    input: Option<String>,
    timeout: Duration,
) -> Result<Output, GitError> {
    wait_with_output_limit(child, input, timeout, u64::MAX)
}

fn wait_with_output_limit(
    mut child: std::process::Child,
    input: Option<String>,
    timeout: Duration,
    output_limit: u64,
) -> Result<Output, GitError> {
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let stdout_reader = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(pipe) = stdout.as_mut() {
            let _ = (&mut *pipe).take(output_limit).read_to_end(&mut buffer);
            // Never close a full-context Git pipe mid-write. Keep draining
            // without retaining data beyond the preview budget.
            if buffer.len() as u64 == output_limit {
                let _ = std::io::copy(pipe, &mut std::io::sink());
            }
        }
        buffer
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(pipe) = stderr.as_mut() {
            let _ = pipe.read_to_end(&mut buffer);
        }
        buffer
    });
    let writer = input.map(|data| {
        let mut stdin = child.stdin.take();
        std::thread::spawn(move || {
            if let Some(pipe) = stdin.as_mut() {
                let _ = pipe.write_all(data.as_bytes());
            }
        })
    });
    if writer.is_none() {
        // `Stdio::null()` already gives the child EOF; dropping is a no-op.
        drop(child.stdin.take());
    }
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GitError::io(format!(
                    "git command timed out after {} seconds",
                    timeout.as_secs()
                )));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => return Err(GitError::io(error.to_string())),
        }
    };
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// What a failed Git invocation actually was.
///
/// Git has no machine-readable error channel: a failed command exits with a
/// status (normally 128 for fatal errors, 1 for ordinary failures) and prints
/// a human-readable message. The exit status is used first; only the cases
/// where Git shares a status code are resolved from the message, and each
/// such fallback is documented on the classification that performs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitErrorKind {
    /// The path is absent from the requested side (index, HEAD or worktree).
    NotInIndex,
    /// The filesystem or Git refused access because of permissions.
    PermissionDenied,
    /// A revision expression did not resolve to an object.
    UnknownRevision,
    /// Git could not be started, timed out, or a local filesystem read/write
    /// failed.
    Io,
    /// Git ran and reported failure; [`GitError::message`] carries its stderr.
    Git,
}

#[derive(Clone, Debug)]
pub struct GitError {
    kind: GitErrorKind,
    message: String,
}

impl GitError {
    /// An unclassified Git failure. Prefer one of the constructors below when
    /// the kind is known.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            kind: GitErrorKind::Git,
            message: message.into(),
        }
    }

    pub fn with_kind(kind: GitErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Git could not be spawned, timed out, or a local file operation failed.
    pub fn io(message: impl Into<String>) -> Self {
        Self::with_kind(GitErrorKind::Io, message)
    }

    pub fn permission_denied(message: impl Into<String>) -> Self {
        Self::with_kind(GitErrorKind::PermissionDenied, message)
    }

    pub fn not_in_index(message: impl Into<String>) -> Self {
        Self::with_kind(GitErrorKind::NotInIndex, message)
    }

    pub fn kind(&self) -> GitErrorKind {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// Explicit text fallback for capabilities Git cannot be asked about.
    ///
    /// `git stash show --include-untracked` does not exist before Git 2.32
    /// and there is no structured capability query for it; the only signal is
    /// its "unknown option" / "usage:" message. This is deliberately narrow
    /// and kept in one place so a changed message is fixed once.
    pub fn is_unsupported_stash_option(&self) -> bool {
        self.kind == GitErrorKind::Git
            && (self.message.contains("unknown option") || self.message.contains("usage:"))
    }
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GitError {}

impl From<String> for GitError {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

impl From<&str> for GitError {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GitFile {
    /// Workspace-relative path shown in the UI. A name that is not valid
    /// UTF-8 arrives C-quoted; use [`GitFile::path_bytes`] for the exact
    /// bytes that Git operations need.
    pub path: String,
    pub orig_path: Option<String>,
    pub index: char,
    pub worktree: char,
    pub staged: bool,
    pub unstaged: bool,
    pub kind: String,
    pub label: String,
}

impl GitFile {
    /// Exact workspace-relative path bytes, decoding the C-quoted form used
    /// for names that are not valid UTF-8.
    pub fn path_bytes(&self) -> Vec<u8> {
        decode_status_path(&self.path)
    }

    pub fn orig_path_bytes(&self) -> Option<Vec<u8>> {
        self.orig_path.as_deref().map(decode_status_path)
    }
}

/// A multi-step Git operation that owns the next commit. Mirrors the
/// `isMergeInProgress` / `isRebaseInProgress` flags in VS Code's Git
/// extension and drives the SCM "Continue" action.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GitOperation {
    #[default]
    None,
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

impl GitOperation {
    pub fn is_active(self) -> bool {
        self != Self::None
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GitStatus {
    pub is_repo: bool,
    pub root: PathBuf,
    pub branch: String,
    /// Tracking branch such as `origin/main`, when one is configured.
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub operation: GitOperation,
    pub files: Vec<GitFile>,
    /// Paths Git reports as ignored after applying every ignore source. A
    /// directory entry keeps Git's trailing slash so descendants can inherit
    /// the ignored state without re-running Git for every row.
    pub ignored: Vec<String>,
    pub error: Option<String>,
}

impl GitStatus {
    pub fn staged(&self) -> impl Iterator<Item = &GitFile> {
        self.files.iter().filter(|file| file.staged)
    }

    pub fn unstaged(&self) -> impl Iterator<Item = &GitFile> {
        self.files.iter().filter(|file| file.unstaged)
    }

    /// Build a lookup for painting ignored FILES rows. This is derived from
    /// Git's own status answer; callers never interpret ignore files.
    pub fn ignore_set(&self) -> GitIgnoreSet<'_> {
        let mut exact = HashSet::new();
        let mut directories = Vec::new();
        for path in &self.ignored {
            if let Some(directory) = path.strip_suffix('/') {
                directories.push(directory);
            } else {
                exact.insert(path.as_str());
            }
        }
        GitIgnoreSet { exact, directories }
    }
}

/// A cheap path lookup over the ignored entries in one [`GitStatus`].
#[derive(Default)]
pub struct GitIgnoreSet<'a> {
    exact: HashSet<&'a str>,
    directories: Vec<&'a str>,
}

impl GitIgnoreSet<'_> {
    pub fn is_ignored(&self, path: &str) -> bool {
        self.exact.contains(path)
            || self.directories.iter().any(|directory| {
                path == *directory
                    || path
                        .strip_prefix(directory)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
    }
}

#[derive(Clone, Debug)]
pub struct GitDiff {
    pub path: String,
    pub staged: bool,
    pub text: String,
    pub binary: bool,
    pub truncated: bool,
}

#[derive(Clone, Debug)]
pub struct GitCommit {
    pub hash: String,
    pub author: String,
    pub date: String,
    pub subject: String,
}

/// Metadata and unified patch for one commit, parsed from `git show`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitDetail {
    pub hash: String,
    pub author: String,
    pub date: String,
    /// Full commit message: subject, blank line, body.
    pub message: String,
    /// Unified patch for the commit, empty for an empty commit.
    pub patch: String,
}

/// Extra arguments for a commit, mirroring the `CommitOptions` the VS Code Git
/// extension passes to `git commit`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommitOptions {
    /// Rewrite the previous commit.
    pub amend: bool,
    /// Add a `Signed-off-by` trailer.
    pub sign_off: bool,
    /// Stage tracked changes before committing (`--all`).
    pub all: bool,
    /// Skip the pre-commit and commit-msg hooks.
    pub no_verify: bool,
    /// Create a commit even when the index is unchanged.
    pub allow_empty: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitBranch {
    pub name: String,
    pub current: bool,
    pub upstream: Option<String>,
    /// Local branch has an upstream and a divergence count.
    pub ahead: u32,
    pub behind: u32,
}

/// Which side of a conflicted file to check out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictSide {
    Ours,
    Theirs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitStash {
    /// Position in the list at the time it was read, for display only.
    pub index: usize,
    /// Commit id of the stash entry. Operations resolve the current
    /// `stash@{n}` from this id, so another stash being added or dropped
    /// between rendering and clicking cannot select the wrong entry.
    pub commit: String,
    pub name: String,
    pub date: String,
}

#[derive(Clone)]
pub struct GitRepo {
    root: PathBuf,
}

impl GitRepo {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, GitError> {
        let root = root.into();
        let root = std::fs::canonicalize(&root)
            .map_err(|error| GitError::new(format!("workspace unavailable: {error}")))?;
        let repo = Self { root };
        let inside = repo.run(&["rev-parse", "--is-inside-work-tree"])?;
        if inside.trim() != "true" {
            return Err(GitError::new("not a git work tree".to_string()));
        }
        Ok(repo)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn stage(&self, paths: &[String]) -> Result<(), GitError> {
        // `-A` is required for deletions: `git add -- deleted.txt` fails with
        // "pathspec did not match" and, for a section-wide stage, takes every
        // other path down with it. VS Code stages through the same flag.
        if paths.is_empty() {
            return Ok(());
        }
        let raw_paths: Vec<Vec<u8>> = paths.iter().map(|path| decode_status_path(path)).collect();
        let root = self.root.to_string_lossy();
        for batch in arg_batches_bytes(&raw_paths) {
            let command = cob_gitcmd::stage_paths_bytes(&root, batch, PathPlatform::host())
                .map_err(|error| GitError::new(error.to_string()))?;
            self.run_command_bytes(&command)?;
        }
        Ok(())
    }

    /// `git reset -- <paths>` needs a HEAD to reset to; before the first
    /// commit, removing the index entries is the equivalent operation.
    fn has_head(&self) -> bool {
        self.run(&["rev-parse", "--verify", "-q", "HEAD"]).is_ok()
    }

    fn unstage_without_head(&self, paths: &[String]) -> Result<(), GitError> {
        let raw_paths: Vec<Vec<u8>> = paths.iter().map(|path| decode_status_path(path)).collect();
        for batch in arg_batches_bytes(&raw_paths) {
            for path in batch {
                check_rel_bytes(path)?;
            }
            let mut args: Vec<Vec<u8>> = vec![
                b"rm".to_vec(),
                b"--cached".to_vec(),
                b"-r".to_vec(),
                b"--".to_vec(),
            ];
            args.extend(batch.iter().cloned());
            self.run_args_bytes(&args)?;
        }
        Ok(())
    }

    pub fn unstage(&self, paths: &[String]) -> Result<(), GitError> {
        if paths.is_empty() {
            return Ok(());
        }
        if !self.has_head() {
            return self.unstage_without_head(paths);
        }
        let root = self.root.to_string_lossy();
        let raw_paths: Vec<Vec<u8>> = paths.iter().map(|path| decode_status_path(path)).collect();
        // `git reset` has no `--pathspec-from-file`, so a large selection is
        // split into command-line-sized batches instead.
        for batch in arg_batches_bytes(&raw_paths) {
            let command = cob_gitcmd::unstage_paths_bytes(&root, batch, PathPlatform::host())
                .map_err(|error| GitError::new(error.to_string()))?;
            self.run_command_bytes(&command)?;
        }
        Ok(())
    }

    pub fn stage_all(&self) -> Result<(), GitError> {
        let root = self.root.to_string_lossy();
        self.run_command(&cob_gitcmd::stage_all(&root)).map(|_| ())
    }

    pub fn unstage_all(&self) -> Result<(), GitError> {
        let root = self.root.to_string_lossy();
        let reset_all = cob_gitcmd::unstage_paths(&root, &[".".to_string()], PathPlatform::host())
            .map_err(|error| GitError::new(error.to_string()))?;
        match self.run_command(&reset_all) {
            Ok(_) => Ok(()),
            Err(error) => {
                // Removing every index entry is only equivalent to unstaging
                // when there is no HEAD to reset to. Running it after any
                // other failure would rewrite the whole index.
                if self.run(&["rev-parse", "--verify", "-q", "HEAD"]).is_err() {
                    self.run(&["rm", "--cached", "-r", "--", "."]).map(|_| ())
                } else {
                    Err(error)
                }
            }
        }
    }

    pub fn commit(&self, message: &str) -> Result<String, GitError> {
        self.commit_with(message, CommitOptions::default())
    }

    /// Full object id of the commit `HEAD` currently points at.
    pub fn head_hash(&self) -> Result<String, GitError> {
        self.run(&["rev-parse", "HEAD"])
            .map(|output| output.trim().to_string())
    }

    /// Commit with the same option set VS Code's Git extension supports.
    /// `amend` without a message reuses the previous commit message.
    pub fn commit_with(&self, message: &str, options: CommitOptions) -> Result<String, GitError> {
        let message = message.trim();
        if message.is_empty() && !options.amend {
            return Err(GitError::new("commit message is empty".to_string()));
        }
        if message.chars().count() > 10_000 {
            return Err(GitError::new("commit message is too long".to_string()));
        }

        let flags = cob_gitcmd::CommitFlags {
            amend: options.amend,
            all: options.all,
            sign_off: options.sign_off,
            no_verify: options.no_verify,
            allow_empty: options.allow_empty,
        };
        let root = self.root.to_string_lossy();
        if message.is_empty() {
            // `--amend` with no message is the "Continue" path: keep the
            // existing message instead of opening an editor.
            self.run_command(&flags.no_edit(&root))
        } else {
            self.run_stdin_command(&flags.file_stdin(&root), message)
        }
    }

    pub fn discard(&self, paths: &[String]) -> Result<(), GitError> {
        let raw_paths: Vec<Vec<u8>> = paths.iter().map(|path| decode_status_path(path)).collect();
        for path in &raw_paths {
            check_rel_bytes(path)?;
        }
        let status = self.status()?;
        let mut tracked = Vec::new();
        let mut untracked = Vec::new();
        for raw in raw_paths {
            if status
                .files
                .iter()
                .find(|file| file.path_bytes() == raw)
                .is_some_and(|file| file.index == '?')
            {
                untracked.push(raw);
            } else {
                tracked.push(raw);
            }
        }
        let root = self.root.to_string_lossy();
        let platform = PathPlatform::host();
        for batch in arg_batches_bytes(&tracked) {
            let command = cob_gitcmd::restore_worktree_paths_bytes(&root, batch, platform)
                .map_err(|error| GitError::new(error.to_string()))?;
            self.run_command_bytes(&command)?;
        }
        for batch in arg_batches_bytes(&untracked) {
            let command = cob_gitcmd::clean_paths_bytes(&root, batch, platform)
                .map_err(|error| GitError::new(error.to_string()))?;
            self.run_command_bytes(&command)?;
        }
        Ok(())
    }

    /// Throw away both the index entry and the working-tree change for a file
    /// that appears in the staged section. Unstages first so newly added files
    /// become untracked and can be removed by [`Self::discard`].
    pub fn discard_staged(&self, paths: &[String]) -> Result<(), GitError> {
        let raw_paths: Vec<Vec<u8>> = paths.iter().map(|path| decode_status_path(path)).collect();
        for path in &raw_paths {
            check_rel_bytes(path)?;
        }
        if paths.is_empty() {
            return Ok(());
        }
        if !self.has_head() {
            // No HEAD to discard towards: drop the index entries, then the
            // existing `discard` removes the now-untracked files.
            self.unstage_without_head(paths)?;
            return self.discard(paths);
        }
        // The server and local UI both send the two sides of a rename.
        // Check every source before reset makes it look like a tracked edit.
        let selected: HashSet<_> = paths.iter().map(String::as_str).collect();
        let mut sources = HashSet::new();
        for file in self.status()?.files {
            if file.index == 'R'
                && selected.contains(file.path.as_str())
                && let Some(orig) = file.orig_path
                && selected.contains(orig.as_str())
            {
                let raw = decode_status_path(&orig);
                match fs::symlink_metadata(self.root.join(os_path(&raw))) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(GitError::new(error.to_string())),
                    Ok(_) => {
                        return Err(GitError::new(format!(
                            "Cannot discard rename: {orig} already exists"
                        )));
                    }
                }
                sources.insert(orig);
            }
        }
        let root = self.root.to_string_lossy();
        for batch in arg_batches_bytes(&raw_paths) {
            let command = cob_gitcmd::unstage_paths_bytes(&root, batch, PathPlatform::host())
                .map_err(|error| GitError::new(error.to_string()))?;
            self.run_command_bytes(&command)?;
        }
        if sources.is_empty() {
            return self.discard(paths);
        }
        // checkout-index without --force also protects files created after the check.
        for source in &sources {
            let command = GitCommand::new(root.as_ref())
                .literal("checkout-index")
                .literal("--")
                .raw_data(decode_status_path(source));
            self.run_command_bytes(&command)?;
        }
        let remaining: Vec<_> = paths
            .iter()
            .filter(|p| !sources.contains(*p))
            .cloned()
            .collect();
        self.discard(&remaining)
    }

    pub fn switch_branch(&self, branch: &str) -> Result<(), GitError> {
        let root = self.root.to_string_lossy();
        let command =
            cob_gitcmd::switch(&root, branch).map_err(|error| GitError::new(error.to_string()))?;
        self.run_command(&command).map(|_| ())
    }

    pub fn create_branch(&self, name: &str) -> Result<(), GitError> {
        let root = self.root.to_string_lossy();
        let command = cob_gitcmd::switch_create(&root, name)
            .map_err(|error| GitError::new(error.to_string()))?;
        self.run_command(&command).map(|_| ())
    }

    pub fn delete_branch(&self, name: &str, force: bool) -> Result<(), GitError> {
        if force {
            // `-D` is only used by the explicit force flow; the shared builder
            // covers the normal `-d` case used by both backends.
            check_branch_name(name)?;
            return self.run(&["branch", "-D", "--", name]).map(|_| ());
        }
        let root = self.root.to_string_lossy();
        let command = cob_gitcmd::branch_delete(&root, name)
            .map_err(|error| GitError::new(error.to_string()))?;
        self.run_command(&command).map(|_| ())
    }

    /// Set the upstream of the current branch and publish it.
    pub fn publish_branch(&self, branch: &str) -> Result<String, GitError> {
        let root = self.root.to_string_lossy();
        let command = cob_gitcmd::push_upstream(&root, branch)
            .map_err(|error| GitError::new(error.to_string()))?;
        self.run_command(&command)
    }

    pub fn set_upstream(&self, branch: &str, upstream: &str) -> Result<(), GitError> {
        check_branch_name(branch)?;
        if upstream.is_empty() || upstream.starts_with('-') {
            return Err(GitError::new("invalid upstream".to_string()));
        }
        self.run(&["branch", "--set-upstream-to", upstream, branch])
            .map(|_| ())
    }

    /// Resolve a conflicted file by taking one side, then stage it.
    pub fn resolve_conflict(&self, path: &str, side: ConflictSide) -> Result<(), GitError> {
        let root = self.root.to_string_lossy();
        let side = match side {
            ConflictSide::Ours => "ours",
            ConflictSide::Theirs => "theirs",
        };
        let raw_path = decode_status_path(path);
        let checkout =
            cob_gitcmd::checkout_side_bytes(&root, side, &raw_path, PathPlatform::host())
                .map_err(|error| GitError::new(error.to_string()))?;
        self.run_command_bytes(&checkout)?;
        self.mark_resolved(path)
    }

    /// Mark a conflict as resolved without changing its content.
    pub fn mark_resolved(&self, path: &str) -> Result<(), GitError> {
        let root = self.root.to_string_lossy();
        let raw_path = decode_status_path(path);
        let command = cob_gitcmd::add_path_bytes(&root, &raw_path, PathPlatform::host())
            .map_err(|error| GitError::new(error.to_string()))?;
        self.run_command_bytes(&command).map(|_| ())
    }

    pub fn merge_continue(&self) -> Result<String, GitError> {
        // A merge commit already has a prepared message; `--no-edit` keeps it
        // without opening an editor.
        let root = self.root.to_string_lossy();
        self.run_command(&cob_gitcmd::merge_continue(&root))
    }

    pub fn merge_abort(&self) -> Result<(), GitError> {
        self.run(&["merge", "--abort"]).map(|_| ())
    }

    pub fn rebase_continue(&self) -> Result<String, GitError> {
        let root = self.root.to_string_lossy();
        self.run_command(&cob_gitcmd::rebase_continue(&root))
    }

    pub fn rebase_abort(&self) -> Result<(), GitError> {
        self.run(&["rebase", "--abort"]).map(|_| ())
    }

    pub fn cherry_pick_continue(&self) -> Result<String, GitError> {
        let root = self.root.to_string_lossy();
        self.run_command(&cob_gitcmd::cherry_pick_continue(&root))
    }

    pub fn revert_continue(&self) -> Result<String, GitError> {
        let root = self.root.to_string_lossy();
        self.run_command(&cob_gitcmd::revert_continue(&root))
    }

    pub fn stash(&self, message: &str, include_untracked: bool) -> Result<String, GitError> {
        let mut args = vec!["stash", "push"];
        if include_untracked {
            args.push("--include-untracked");
        }
        if !message.trim().is_empty() {
            args.push("-m");
            args.push(message.trim());
        }
        self.run(&args)
    }

    pub fn stash_apply(&self, commit: &str, pop: bool) -> Result<String, GitError> {
        let reference = self.stash_reference(commit)?;
        self.run(&[
            "stash",
            if pop { "pop" } else { "apply" },
            reference.as_str(),
        ])
    }

    pub fn stash_drop(&self, commit: &str) -> Result<(), GitError> {
        let reference = self.stash_reference(commit)?;
        self.run(&["stash", "drop", &reference]).map(|_| ())
    }

    pub fn fetch(&self) -> Result<String, GitError> {
        let root = self.root.to_string_lossy();
        self.run_command(&cob_gitcmd::fetch(&root))
    }

    pub fn pull(&self) -> Result<String, GitError> {
        let root = self.root.to_string_lossy();
        self.run_command(&cob_gitcmd::pull(&root))
    }

    pub fn push(&self) -> Result<String, GitError> {
        let root = self.root.to_string_lossy();
        match self.run_command(&cob_gitcmd::push(&root)) {
            Ok(output) => Ok(output),
            // Only a push without an upstream is retried with `-u`. Retrying
            // every failure re-ran authentication, network and non-fast-
            // forward failures with a different command.
            Err(error) if !self.has_upstream() => {
                let branch = self
                    .run(&["rev-parse", "--abbrev-ref", "HEAD"])
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if branch.is_empty() || branch == "HEAD" {
                    return Err(error);
                }
                match cob_gitcmd::push_upstream(&root, &branch) {
                    Ok(command) => self.run_command(&command),
                    Err(_) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Whether the current branch has a configured upstream. This is the
    /// structured signal for the `push -u` retry; no error text is involved.
    fn has_upstream(&self) -> bool {
        self.run(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"])
            .is_ok()
    }

    /// Run a command built by the shared `cob-gitcmd` layer. The same value
    /// renders the remote shell form, so local and SSH stay in step.
    fn run_command(&self, command: &GitCommand) -> Result<String, GitError> {
        let args = command.args();
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(&refs)
    }

    /// Run a command whose path arguments must reach Git as exact bytes.
    fn run_command_bytes(&self, command: &GitCommand) -> Result<Vec<u8>, GitError> {
        self.run_args_bytes(&command.args_bytes())
    }

    fn run_stdin_command(&self, command: &GitCommand, input: &str) -> Result<String, GitError> {
        let args = command.args();
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run_stdin(&refs, input)
    }

    fn run(&self, args: &[&str]) -> Result<String, GitError> {
        self.run_bytes(args)
            .map(|bytes| String::from_utf8_lossy(&bytes).to_string())
    }

    fn run_bytes(&self, args: &[&str]) -> Result<Vec<u8>, GitError> {
        let mut command = pinned_command(&self.root);
        command.args(args);
        let child = command
            .spawn()
            .map_err(|error| GitError::io(format!("git not available: {error}")))?;
        let output = wait_with_timeout(child, None, COMMAND_TIMEOUT)?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(git_failure(&output))
        }
    }

    fn run_args_bytes(&self, args: &[Vec<u8>]) -> Result<Vec<u8>, GitError> {
        let mut command = pinned_command(&self.root);
        for arg in args {
            command.arg(os_argument(arg));
        }
        let child = command
            .spawn()
            .map_err(|error| GitError::io(format!("git not available: {error}")))?;
        let output = wait_with_timeout(child, None, COMMAND_TIMEOUT)?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(git_failure(&output))
        }
    }

    fn run_stdin(&self, args: &[&str], input: &str) -> Result<String, GitError> {
        let mut command = pinned_command(&self.root);
        command.args(args).stdin(Stdio::piped());
        let child = command
            .spawn()
            .map_err(|error| GitError::io(format!("git not available: {error}")))?;
        let output = wait_with_timeout(child, Some(input.to_string()), COMMAND_TIMEOUT)?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).to_string())
        } else {
            Err(git_failure(&output))
        }
    }
}

/// One OS argument from raw repository bytes. POSIX passes the bytes through;
/// Windows command lines are UTF-16, so the lossy form is the only option.
fn os_argument(bytes: &[u8]) -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(bytes.to_vec())
    }
    #[cfg(not(unix))]
    {
        std::ffi::OsString::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn git_failure(output: &Output) -> GitError {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let message = if stderr.is_empty() {
        if stdout.is_empty() {
            "git command failed".to_string()
        } else {
            stdout
        }
    } else {
        stderr
    };
    GitError::with_kind(classify_failure(output.status.code(), &message), message)
}

/// Map a failed Git invocation to a kind.
///
/// The exit status is used first: a process with no status (killed by a
/// signal) is an I/O-level failure. Git uses status 128 for nearly every
/// fatal error, so the remaining cases are resolved from its message, which
/// is the only error channel Git offers.
fn classify_failure(code: Option<i32>, message: &str) -> GitErrorKind {
    if code.is_none() {
        return GitErrorKind::Io;
    }
    let lower = message.to_ascii_lowercase();
    if lower.contains("permission denied")
        || lower.contains("access is denied")
        || lower.contains("operation not permitted")
    {
        return GitErrorKind::PermissionDenied;
    }
    if code == Some(128)
        && (lower.contains("unknown revision")
            || lower.contains("bad revision")
            || lower.contains("invalid object name")
            || lower.contains("not a valid object name")
            || lower.contains("ambiguous argument")
            || lower.contains("needed a single revision"))
    {
        return GitErrorKind::UnknownRevision;
    }
    GitErrorKind::Git
}

/// Parse the text `git status --porcelain=v2 --branch` output used by the SSH
/// backend. Paths are workspace-relative because the command sets
/// `status.relativePaths=true`; Git C-quotes unusual names, which the shared
/// path codec decodes.
pub fn parse_status(output: &str, root: PathBuf) -> GitStatus {
    let mut status = empty_status(root);
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            status.branch = rest.trim().to_string();
            continue;
        }
        if let Some(rest) = line.strip_prefix("# branch.upstream ") {
            let upstream = rest.trim();
            if !upstream.is_empty() {
                status.upstream = Some(upstream.to_string());
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("# branch.ab ") {
            for token in rest.split_whitespace() {
                if let Some(value) = token.strip_prefix('+') {
                    status.ahead = value.parse().unwrap_or(0);
                }
                if let Some(value) = token.strip_prefix('-') {
                    status.behind = value.parse().unwrap_or(0);
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("1 ") {
            let fields: Vec<&str> = rest.splitn(8, ' ').collect();
            if fields.len() == 8
                && let Some(file) = parse_file(fields[0], &status_text_path(fields[7]), None)
            {
                status.files.push(file);
            }
        } else if let Some(rest) = line.strip_prefix("2 ") {
            // `<X><score>` is its own field; the new and original paths are
            // tab-separated after it.
            let fields: Vec<&str> = rest.splitn(9, ' ').collect();
            if fields.len() == 9 {
                let (path, orig) = fields[8]
                    .split_once('\t')
                    .map(|(path, orig)| (path, Some(orig)))
                    .unwrap_or((fields[8], None));
                if let Some(file) = parse_file(
                    fields[0],
                    &status_text_path(path),
                    orig.map(status_text_path),
                ) {
                    status.files.push(file);
                }
            }
        } else if let Some(rest) = line.strip_prefix("u ") {
            let fields: Vec<&str> = rest.splitn(10, ' ').collect();
            if fields.len() == 10
                && let Some(file) = parse_file("UU", &status_text_path(fields[9]), None)
            {
                status.files.push(file);
            }
        } else if let Some(path) = line.strip_prefix("? ") {
            status.files.push(untracked_file(status_text_path(path)));
        } else if let Some(path) = line.strip_prefix("! ") {
            status.ignored.push(status_text_path(path));
        }
    }
    // A workspace below the repository root also sees changes above it; those
    // paths start with `../`. They are outside this API's workspace scope and
    // must never reach `root.join(path)`.
    status
        .files
        .retain(|file| is_workspace_relative_bytes(&decode_status_path(&file.path)));
    status
        .ignored
        .retain(|path| is_workspace_relative_bytes(&decode_status_path(path)));
    status
}

/// Parse `git status --porcelain=v2 --branch -z` output.
///
/// With `-z`, Git reports paths relative to the repository root even for a
/// subdirectory workspace. `prefix` is the workspace's repo-root-relative
/// prefix (`git rev-parse --show-prefix`, ending in `/`), so entries outside
/// the workspace are dropped and the rest become workspace-relative. Records
/// are NUL-separated, and a rename/copy record is followed by its original
/// path as a separate NUL-terminated record.
pub fn parse_status_bytes(output: &[u8], root: PathBuf) -> GitStatus {
    parse_status_bytes_with_prefix(output, root, b"")
}

pub fn parse_status_bytes_with_prefix(output: &[u8], root: PathBuf, prefix: &[u8]) -> GitStatus {
    let mut status = empty_status(root);
    let mut records: Vec<&[u8]> = output.split(|byte| *byte == 0).collect();
    if records.last().is_some_and(|record| record.is_empty()) {
        records.pop();
    }
    let mut index = 0;
    while index < records.len() {
        let record = records[index];
        index += 1;
        if record.is_empty() {
            continue;
        }
        if let Some(rest) = record.strip_prefix(b"# branch.head ") {
            status.branch = utf8_lossy_trim(rest);
            continue;
        }
        if let Some(rest) = record.strip_prefix(b"# branch.upstream ") {
            let upstream = utf8_lossy_trim(rest);
            if !upstream.is_empty() {
                status.upstream = Some(upstream);
            }
            continue;
        }
        if let Some(rest) = record.strip_prefix(b"# branch.ab ") {
            for token in String::from_utf8_lossy(rest).split_whitespace() {
                if let Some(value) = token.strip_prefix('+') {
                    status.ahead = value.parse().unwrap_or(0);
                }
                if let Some(value) = token.strip_prefix('-') {
                    status.behind = value.parse().unwrap_or(0);
                }
            }
            continue;
        }
        if let Some(rest) = record.strip_prefix(b"1 ") {
            let fields: Vec<&[u8]> = rest.splitn(8, |byte| *byte == b' ').collect();
            if fields.len() == 8
                && let Some(path) = workspace_path(fields[7], prefix)
                && let Some(file) = parse_file_bytes(fields[0], path, None)
            {
                status.files.push(file);
            }
        } else if let Some(rest) = record.strip_prefix(b"2 ") {
            // The rename/copy score (`R100`) is its own field; the new path is
            // the last fixed field and the original path is the next record.
            let fields: Vec<&[u8]> = rest.splitn(9, |byte| *byte == b' ').collect();
            if fields.len() == 9 {
                let orig = records
                    .get(index)
                    .copied()
                    .and_then(|path| workspace_path(path, prefix));
                if records.get(index).is_some() {
                    index += 1;
                }
                if let Some(path) = workspace_path(fields[8], prefix)
                    && let Some(file) = parse_file_bytes(fields[0], path, orig)
                {
                    status.files.push(file);
                }
            }
        } else if let Some(rest) = record.strip_prefix(b"u ") {
            let fields: Vec<&[u8]> = rest.splitn(10, |byte| *byte == b' ').collect();
            if fields.len() == 10
                && let Some(path) = workspace_path(fields[9], prefix)
                && let Some(file) = parse_file_bytes(b"UU", path, None)
            {
                status.files.push(file);
            }
        } else if let Some(path) = record.strip_prefix(b"? ")
            && let Some(path) = workspace_path(path, prefix)
        {
            status.files.push(untracked_file(status_path_string(path)));
        } else if let Some(path) = record.strip_prefix(b"! ")
            && let Some(path) = workspace_path(path, prefix)
        {
            status.ignored.push(status_path_string(path));
        }
    }
    status
        .files
        .retain(|file| is_workspace_relative_bytes(&decode_status_path(&file.path)));
    status
        .ignored
        .retain(|path| is_workspace_relative_bytes(&decode_status_path(path)));
    status
}

fn empty_status(root: PathBuf) -> GitStatus {
    GitStatus {
        is_repo: true,
        root,
        branch: "detached".to_string(),
        upstream: None,
        ahead: 0,
        behind: 0,
        operation: GitOperation::None,
        files: Vec::new(),
        ignored: Vec::new(),
        error: None,
    }
}

fn untracked_file(path: String) -> GitFile {
    GitFile {
        path,
        orig_path: None,
        index: '?',
        worktree: '?',
        staged: false,
        unstaged: true,
        kind: "untracked".to_string(),
        label: "U".to_string(),
    }
}

/// The workspace-relative part of a repo-root-relative status path, or `None`
/// when the entry belongs to another part of the repository.
fn workspace_path<'a>(path: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
    if prefix.is_empty() {
        Some(path)
    } else {
        path.strip_prefix(prefix)
    }
}

/// A workspace-relative path from the text porcelain form.
fn status_text_path(path: &str) -> String {
    status_path_string(&decode_status_path(path))
}

fn utf8_lossy_trim(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_string()
}

fn is_workspace_relative_bytes(path: &[u8]) -> bool {
    let drive_absolute = path.len() >= 2 && path[0].is_ascii_alphabetic() && path[1] == b':';
    !path.is_empty()
        && !path.starts_with(b"/")
        && !path.starts_with(b"\\")
        && !drive_absolute
        && !path
            .split(|byte| *byte == b'/' || *byte == b'\\')
            .any(|component| component == b"..")
}

/// Render raw status path bytes as the `String` kept in [`GitFile::path`].
///
/// A valid UTF-8 name without control characters is kept exactly as it is, so
/// ordinary paths look unchanged. Anything else (a name that is not UTF-8 on
/// POSIX, a control character, or a leading quote) is C-quoted the way Git's
/// default `core.quotePath` display does. The representation is reversible:
/// [`decode_status_path`] recovers the exact bytes for every Git operation.
fn status_path_string(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        let needs_quote = text.starts_with('"') || text.chars().any(char::is_control);
        if !needs_quote {
            return text.to_string();
        }
    }
    quote_status_path(bytes)
}

fn quote_status_path(bytes: &[u8]) -> String {
    let mut quoted = String::from("\"");
    for &byte in bytes {
        match byte {
            b'"' | b'\\' => {
                quoted.push('\\');
                quoted.push(byte as char);
            }
            0x07 => quoted.push_str("\\a"),
            0x08 => quoted.push_str("\\b"),
            0x09 => quoted.push_str("\\t"),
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

/// Recover the exact bytes from a [`GitFile::path`] representation.
pub fn decode_status_path(path: &str) -> Vec<u8> {
    let bytes = path.as_bytes();
    if bytes.len() < 2 || !bytes.starts_with(b"\"") || !bytes.ends_with(b"\"") {
        return bytes.to_vec();
    }
    let end = bytes.len() - 1;
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 1;
    while index < end {
        let byte = bytes[index];
        if byte == b'\\' && index + 1 < end {
            index += 1;
            match bytes[index] {
                b'\\' => out.push(b'\\'),
                b'"' => out.push(b'"'),
                b'a' => out.push(0x07),
                b'b' => out.push(0x08),
                b't' => out.push(b'\t'),
                b'n' => out.push(b'\n'),
                b'v' => out.push(0x0b),
                b'f' => out.push(0x0c),
                b'r' => out.push(b'\r'),
                b'0'..=b'7' => {
                    let mut value = (bytes[index] - b'0') as u32;
                    let mut digits = 1;
                    while digits < 3 && index + 1 < end && (b'0'..=b'7').contains(&bytes[index + 1])
                    {
                        index += 1;
                        value = value * 8 + (bytes[index] - b'0') as u32;
                        digits += 1;
                    }
                    out.push(value as u8);
                }
                other => {
                    out.push(b'\\');
                    out.push(other);
                }
            }
        } else {
            out.push(byte);
        }
        index += 1;
    }
    out
}

pub fn parse_branches(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Parse `for-each-ref --format=%(refname:short)%09%(upstream:short)%09%(upstream:track)%09%(HEAD)`.
pub fn parse_branches_detailed(output: &str) -> Vec<GitBranch> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let name = parts.next()?.trim();
            if name.is_empty() {
                return None;
            }
            let upstream = parts.next().unwrap_or("").trim();
            let track = parts.next().unwrap_or("").trim();
            let head = parts.next().unwrap_or("").trim();
            let (ahead, behind) = parse_track(track);
            Some(GitBranch {
                name: name.to_string(),
                current: head == "*",
                upstream: (!upstream.is_empty()).then(|| upstream.to_string()),
                ahead,
                behind,
            })
        })
        .collect()
}

fn parse_track(track: &str) -> (u32, u32) {
    let mut ahead = 0;
    let mut behind = 0;
    for token in track.trim_matches(|ch| ch == '[' || ch == ']').split(',') {
        let token = token.trim();
        if let Some(value) = token.strip_prefix("ahead ") {
            ahead = value.parse().unwrap_or(0);
        } else if let Some(value) = token.strip_prefix("behind ") {
            behind = value.parse().unwrap_or(0);
        } else if token == "gone" {
            // Upstream was deleted; the branch is neither ahead nor behind.
        }
    }
    (ahead, behind)
}

/// Parse `stash list --format=%gd%x09%ci%x09%gs`.
pub fn parse_stash_list(output: &str) -> Vec<GitStash> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, '\t');
            let commit = parts.next()?.trim();
            let reference = parts.next()?.trim();
            let date = parts.next().unwrap_or("").trim().to_string();
            let name = parts.next().unwrap_or("").trim().to_string();
            let index = reference
                .strip_prefix("stash@{")?
                .strip_suffix('}')
                .and_then(|index| index.parse().ok())?;
            if commit.is_empty() {
                return None;
            }
            Some(GitStash {
                index,
                commit: commit.to_string(),
                name,
                date,
            })
        })
        .collect()
}

fn check_branch_name(branch: &str) -> Result<(), GitError> {
    cob_gitcmd::check_branch(branch).map_err(|error| GitError::new(error.to_string()))
}

pub fn parse_log(output: &str) -> Vec<GitCommit> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, '\t');
            Some(GitCommit {
                hash: parts.next()?.to_string(),
                author: parts.next()?.to_string(),
                date: parts.next()?.to_string(),
                subject: parts.next()?.to_string(),
            })
        })
        .collect()
}

/// Parse `git show --format=fuller --patch` into commit metadata and its
/// patch. The patch starts at the first `diff --git ` line, so a commit with
/// no changes keeps an empty patch instead of failing.
pub fn parse_commit_detail(output: &str) -> CommitDetail {
    let mut patch_start = output.len();
    let mut offset = 0;
    for line in output.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            patch_start = offset;
            break;
        }
        offset += line.len();
    }
    let header = &output[..patch_start];
    let patch = output[patch_start..].to_string();

    let mut lines = header.lines();
    let hash = lines
        .next()
        .and_then(|line| line.strip_prefix("commit "))
        .unwrap_or("")
        .trim()
        .to_string();
    let mut author = String::new();
    let mut date = String::new();
    let mut in_message = false;
    let mut message_lines = Vec::new();
    for line in lines {
        if in_message {
            message_lines.push(line.strip_prefix("    ").unwrap_or(line));
        } else if let Some(value) = line.strip_prefix("Author:") {
            author = value.trim().to_string();
        } else if let Some(value) = line.strip_prefix("AuthorDate:") {
            date = value.trim().to_string();
        } else if line.is_empty() {
            in_message = true;
        }
    }
    let message = message_lines.join("\n").trim_end().to_string();
    CommitDetail {
        hash,
        author,
        date,
        message,
        patch,
    }
}

fn parse_file_bytes(xy: &[u8], path: &[u8], orig_path: Option<&[u8]>) -> Option<GitFile> {
    let xy = std::str::from_utf8(xy).ok()?;
    parse_file(
        xy,
        &status_path_string(path),
        orig_path.map(status_path_string),
    )
}

fn parse_file(xy: &str, path: &str, orig_path: Option<String>) -> Option<GitFile> {
    let mut chars = xy.chars();
    let index = chars.next()?;
    let worktree = chars.next().unwrap_or('.');
    let staged = index != '.' && index != '?' && index != ' ';
    let unstaged = worktree != '.' && worktree != ' ';
    let label_char = if unstaged && worktree != '?' {
        worktree
    } else {
        index
    };
    let label = match label_char {
        'M' => "M",
        'A' => "A",
        'D' => "D",
        'R' => "R",
        'C' => "C",
        // A conflict must not look like an untracked file: VS Code uses `!`
        // for conflicted resources and `U` for untracked ones.
        'U' => "!",
        'T' => "T",
        '?' => "U",
        '!' => "I",
        _ => "M",
    };
    let kind = match label {
        "M" => "modified",
        "A" => "added",
        "D" => "deleted",
        "R" => "renamed",
        "C" => "copied",
        "!" => "conflict",
        "U" => "untracked",
        "T" => "typechange",
        "I" => "ignored",
        _ => "modified",
    };
    Some(GitFile {
        path: path.to_string(),
        orig_path,
        index,
        worktree,
        staged,
        unstaged,
        kind: kind.to_string(),
        label: label.to_string(),
    })
}

/// Split a raw path list into batches that each fit one command line. Order
/// is preserved, and an empty list yields no batches.
fn arg_batches_bytes(paths: &[Vec<u8>]) -> Vec<&[Vec<u8>]> {
    let mut batches = Vec::new();
    let mut start = 0;
    let mut used = 0;
    for (index, path) in paths.iter().enumerate() {
        // Three bytes covers the separating space and quoting.
        let cost = path.len() + 3;
        if index > start && used + cost > ARGV_BATCH_BYTES {
            batches.push(&paths[start..index]);
            start = index;
            used = 0;
        }
        used += cost;
    }
    if start < paths.len() {
        batches.push(&paths[start..]);
    }
    batches
}

fn check_rel_bytes(path: &[u8]) -> Result<(), GitError> {
    // One authority with the remote backend; Windows rejects drive paths and
    // alternate data streams, POSIX keeps `:` and `\` as legal file bytes.
    cob_gitcmd::check_path_bytes(path, PathPlatform::host())
        .map_err(|error| GitError::new(error.to_string()))
}

/// A filesystem path from raw repository bytes. POSIX keeps the bytes;
/// Windows joins through the lossy text form because its paths are UTF-16.
fn os_path(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

#[cfg(test)]
mod tests;
