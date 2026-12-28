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

mod review;
pub use review::GitWorktree;

/// Largest single file the diff viewer handles. A file larger than this is
/// reported as truncated instead of being loaded into memory; the same limit
/// caps `git diff` text so the viewer never sees more than one such file.
const FILE_LIMIT: usize = 2 * 1024 * 1024;
/// Lines of context shown around each change, matching Git's default.
const CONTEXT_LINES: usize = 3;
/// Hunk rows are not rendered past this point; the viewer shows a notice and
/// disables per-change reversions instead.
const MAX_DIFF_LINES: usize = 50_000;
const UTF8_BOM: &[u8] = &[0xef, 0xbb, 0xbf];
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

/// One hunk parsed from `git diff`. The path and side are captured when the
/// text is parsed, so a hunk can only be applied to the file and index side it
/// came from.
#[derive(Clone, Debug)]
pub struct GitHunk {
    path: String,
    staged: bool,
    header: String,
    old_start: usize,
    old_lines: usize,
    new_start: usize,
    new_lines: usize,
    body: String,
}

impl GitHunk {
    /// File path the hunk was parsed for.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Whether the hunk came from a staged (`--cached`) diff.
    pub fn staged(&self) -> bool {
        self.staged
    }

    pub fn header(&self) -> &str {
        &self.header
    }

    pub fn body(&self) -> &str {
        &self.body
    }

    pub fn old_start(&self) -> usize {
        self.old_start
    }

    pub fn old_lines(&self) -> usize {
        self.old_lines
    }

    pub fn new_start(&self) -> usize {
        self.new_start
    }

    pub fn new_lines(&self) -> usize {
        self.new_lines
    }

    /// Exact path bytes this hunk was parsed for.
    fn path_bytes(&self) -> Vec<u8> {
        decode_status_path(&self.path)
    }

    /// Unified patch for this hunk, bound to the path it was parsed from.
    pub fn patch(&self) -> String {
        let path = self.path_bytes();
        let old = patch_path_bytes("a/", &path);
        let new = patch_path_bytes("b/", &path);
        format!(
            "diff --git {old} {new}\n--- {old}\n+++ {new}\n{}\n{}",
            self.header, self.body
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffRowKind {
    Context,
    Added,
    Removed,
    Modified,
}

/// One aligned row of a side-by-side diff. `old_pos`/`new_pos` are the
/// zero-based line cursors *before* the row, which is what makes a hunk's
/// line ranges exact even when the first row only exists on one side.
#[derive(Clone, Debug)]
pub struct DiffRow {
    pub kind: DiffRowKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub old_text: Option<String>,
    pub new_text: Option<String>,
    pub old_pos: usize,
    pub new_pos: usize,
}

impl DiffRow {
    fn consumes_old(&self) -> bool {
        self.old_text.is_some()
    }

    fn consumes_new(&self) -> bool {
        self.new_text.is_some()
    }
}

/// One hunk of a [`FileDiff`]. Fields are private so a hunk can only be read
/// through its diff and never built by a caller.
#[derive(Clone, Debug)]
pub struct DiffHunk {
    /// Zero-based first line on each side, including leading context.
    old_start: usize,
    old_len: usize,
    new_start: usize,
    new_len: usize,
    /// Row range in [`FileDiff::rows`], end exclusive.
    first_row: usize,
    last_row: usize,
    /// Absolute row index of the first added/removed/modified row.
    first_change_row: usize,
    change_rows: usize,
}

impl DiffHunk {
    pub fn old_start(&self) -> usize {
        self.old_start
    }

    pub fn old_len(&self) -> usize {
        self.old_len
    }

    pub fn new_start(&self) -> usize {
        self.new_start
    }

    pub fn new_len(&self) -> usize {
        self.new_len
    }

    pub fn first_row(&self) -> usize {
        self.first_row
    }

    pub fn last_row(&self) -> usize {
        self.last_row
    }

    pub fn first_change_row(&self) -> usize {
        self.first_change_row
    }

    pub fn change_rows(&self) -> usize {
        self.change_rows
    }
}

/// A whole-file, two-sided diff suitable for a VS Code-style diff editor.
///
/// The old side is HEAD for staged changes and the index for unstaged ones;
/// the new side is the index and the working tree respectively.
#[derive(Clone, Debug)]
pub struct FileDiff {
    /// Opaque optimistic concurrency token for this pair of unmodified sources.
    pub review_id: Option<String>,
    pub path: String,
    pub old_path: String,
    pub staged: bool,
    /// This compares two files on one side-by-side canvas instead of showing
    /// a Git baseline against a working/index side.
    pub is_comparison: bool,
    pub old_exists: bool,
    pub new_exists: bool,
    /// Git file modes (`0o100644`, `0o100755`, `0o120000`). `None` means the
    /// side does not exist or the mode is unknown; `file_diff` fills the real
    /// values from `git diff --raw`.
    pub old_mode: Option<u32>,
    pub new_mode: Option<u32>,
    pub old_lines: Vec<String>,
    pub new_lines: Vec<String>,
    pub old_ends_with_newline: bool,
    pub new_ends_with_newline: bool,
    pub old_crlf: bool,
    pub old_bom: bool,
    pub new_crlf: bool,
    pub new_bom: bool,
    pub binary: bool,
    pub truncated: bool,
    pub rows: Vec<DiffRow>,
    pub hunks: Vec<DiffHunk>,
    pub additions: usize,
    pub deletions: usize,
}

/// Quote a path for a patch header the way `git diff` does: C-style quoting
/// only when the path contains characters Git would otherwise misparse. Patch
/// headers are text, so a path that is not valid UTF-8 is emitted as Git's
/// C-style escape, which `git apply` decodes back to the exact bytes.
fn quote_patch_bytes(path: &[u8]) -> String {
    let needs_quotes = path
        .iter()
        .any(|byte| *byte == b'"' || *byte == b'\\' || *byte < 0x20 || *byte >= 0x7f);
    if !needs_quotes {
        return String::from_utf8_lossy(path).into_owned();
    }
    let mut quoted = String::from("\"");
    for &byte in path {
        match byte {
            b'"' | b'\\' => {
                quoted.push('\\');
                quoted.push(byte as char);
            }
            0x07 => quoted.push_str("\\a"),
            0x08 => quoted.push_str("\\b"),
            0x0c => quoted.push_str("\\f"),
            b'\n' => quoted.push_str("\\n"),
            b'\r' => quoted.push_str("\\r"),
            b'\t' => quoted.push_str("\\t"),
            0x0b => quoted.push_str("\\v"),
            0x20..=0x7e => quoted.push(byte as char),
            _ => quoted.push_str(&format!("\\{byte:03o}")),
        }
    }
    quoted.push('"');
    quoted
}

/// `prefix` plus raw path bytes, quoted as one patch-header path. The prefix
/// is part of the quoted string (`"a/..."`), exactly as Git writes it.
fn patch_path_bytes(prefix: &str, path: &[u8]) -> String {
    let mut bytes = Vec::with_capacity(prefix.len() + path.len());
    bytes.extend_from_slice(prefix.as_bytes());
    bytes.extend_from_slice(path);
    quote_patch_bytes(&bytes)
}

/// Append one unified-diff line. `no_newline` emits Git's marker, which is
/// required when the content line is the file's last line and lacks a final
/// newline; without it `git apply` rejects the patch.
fn push_patch_line(patch: &mut String, prefix: char, text: &str, no_newline: bool, crlf: bool) {
    patch.push(prefix);
    patch.push_str(text);
    // The CR belongs to the LF terminator, exactly as in `encode_lines`: a last
    // line without a newline has no trailing CR either. Emitting one made
    // `git apply` reject every CRLF file whose final newline was missing.
    if crlf && !no_newline {
        patch.push('\r');
    }
    patch.push('\n');
    if no_newline {
        patch.push_str("\\ No newline at end of file\n");
    }
}

impl FileDiff {
    /// Build the model from raw bytes. `None` means the side does not exist
    /// (for example a newly added file has no HEAD contents).
    pub fn build(
        path: &str,
        old_path: &str,
        staged: bool,
        old: Option<&[u8]>,
        new: Option<&[u8]>,
        truncated: bool,
    ) -> Self {
        let mut diff = Self {
            review_id: None,
            path: path.to_string(),
            old_path: old_path.to_string(),
            staged,
            is_comparison: false,
            old_exists: old.is_some(),
            new_exists: new.is_some(),
            old_mode: old.map(|_| 0o100644),
            new_mode: new.map(|_| 0o100644),
            old_lines: Vec::new(),
            new_lines: Vec::new(),
            old_ends_with_newline: false,
            new_ends_with_newline: false,
            old_crlf: false,
            old_bom: false,
            new_crlf: false,
            new_bom: false,
            binary: false,
            truncated,
            rows: Vec::new(),
            hunks: Vec::new(),
            additions: 0,
            deletions: 0,
        };

        let old_decoded = old.and_then(decode_text);
        let new_decoded = new.and_then(decode_text);
        if old.is_some() && old_decoded.is_none() || new.is_some() && new_decoded.is_none() {
            diff.binary = true;
            return diff;
        }
        let old_decoded = old_decoded.unwrap_or_default();
        let new_decoded = new_decoded.unwrap_or_default();
        diff.old_ends_with_newline = old_decoded.ends_with_newline;
        diff.new_ends_with_newline = new_decoded.ends_with_newline;
        diff.old_crlf = old_decoded.crlf;
        diff.old_bom = old_decoded.bom;
        diff.new_crlf = new_decoded.crlf;
        diff.new_bom = new_decoded.bom;
        diff.old_lines = old_decoded.lines;
        diff.new_lines = new_decoded.lines;

        if diff.truncated
            || diff.old_lines.len().saturating_add(diff.new_lines.len()) > MAX_DIFF_LINES
        {
            diff.truncated = true;
            diff.old_lines.clear();
            diff.new_lines.clear();
            return diff;
        }

        let (rows, hunks) = build_aligned_diff(&diff.old_lines, &diff.new_lines);
        let (additions, deletions) = count_diff_rows(&rows);
        diff.additions = additions;
        diff.deletions = deletions;
        diff.rows = rows;
        diff.hunks = hunks;
        diff.review_id = review::review_id(&diff, old, new);
        diff
    }

    /// Build a user-selected two-file comparison. `path` is the right side and
    /// `old_path` is the left side.
    pub fn compare(
        path: &str,
        old_path: &str,
        old: Option<&[u8]>,
        new: Option<&[u8]>,
        truncated: bool,
    ) -> Self {
        let mut diff = Self::build(path, old_path, false, old, new, truncated);
        diff.is_comparison = true;
        diff.review_id = None;
        diff
    }

    /// Recompute the right side after it was edited in the diff editor. The
    /// left side stays the same; only the working-tree text changed.
    pub fn update_working_text(&mut self, text: &str) {
        self.review_id = None;
        let Some(decoded) = decode_text(text.as_bytes()) else {
            self.binary = true;
            self.rows.clear();
            self.hunks.clear();
            return;
        };
        self.new_lines = decoded.lines;
        self.new_ends_with_newline = decoded.ends_with_newline;
        // The editor buffer is normalised to LF and never carries a BOM, so
        // `decoded` cannot describe the file's on-disk encoding. Keep what the
        // working tree had when the diff was loaded: a later save or hunk
        // revert must write the original EOL/BOM back.
        self.new_exists = true;
        self.binary = false;
        if self.old_lines.len().saturating_add(self.new_lines.len()) > MAX_DIFF_LINES {
            // The edited buffer can still be larger than the aligned-diff
            // budget; do not build a rows vector the view refuses to paint.
            self.truncated = true;
            self.rows.clear();
            self.hunks.clear();
            return;
        }
        let (rows, hunks) = build_aligned_diff(&self.old_lines, &self.new_lines);
        let (additions, deletions) = count_diff_rows(&rows);
        self.additions = additions;
        self.deletions = deletions;
        self.rows = rows;
        self.hunks = hunks;
    }

    fn hunk(&self, index: usize) -> Result<&DiffHunk, GitError> {
        self.hunks
            .get(index)
            .ok_or_else(|| GitError::new("hunk is out of range"))
    }

    /// The working-tree bytes that result from reverting exactly one hunk.
    /// The boolean is true when the file should be removed because reverting
    /// leaves a newly added file empty.
    pub fn reverted_worktree_bytes(&self, hunk_index: usize) -> Result<(Vec<u8>, bool), GitError> {
        if self.binary {
            return Err(GitError::new("binary file cannot be reverted hunk by hunk"));
        }
        if self.truncated {
            return Err(GitError::new(
                "diff is truncated; discard the whole file instead",
            ));
        }
        let hunk = self.hunk(hunk_index)?;
        let new_end = hunk.new_start + hunk.new_len;
        if hunk.old_start + hunk.old_len > self.old_lines.len() || new_end > self.new_lines.len() {
            return Err(GitError::new("hunk is out of range"));
        }
        let mut lines = Vec::new();
        lines.extend_from_slice(&self.new_lines[..hunk.new_start]);
        lines.extend_from_slice(&self.old_lines[hunk.old_start..hunk.old_start + hunk.old_len]);
        lines.extend_from_slice(&self.new_lines[new_end..]);

        let delete = lines.is_empty() && !self.old_exists && self.new_exists;
        if delete {
            return Ok((Vec::new(), true));
        }
        let ends_with_newline = if lines.is_empty() {
            false
        } else if new_end == self.new_lines.len() {
            self.old_ends_with_newline
        } else {
            self.new_ends_with_newline
        };
        let (crlf, bom) = if self.new_exists {
            (self.new_crlf, self.new_bom)
        } else {
            (self.old_crlf, self.old_bom)
        };
        Ok((encode_lines(&lines, ends_with_newline, crlf, bom), delete))
    }

    /// Unified patch for one hunk, used to revert a staged change in the index.
    pub fn patch_for_hunk(&self, hunk_index: usize) -> Result<String, GitError> {
        if self.binary || self.truncated {
            return Err(GitError::new(
                "binary or truncated diff cannot be reverted by hunk",
            ));
        }
        let hunk = self.hunk(hunk_index)?;
        let old_start = if self.old_exists {
            hunk.old_start + 1
        } else {
            0
        };
        let old_lines = if self.old_exists { hunk.old_len } else { 0 };
        let new_start = if self.new_exists {
            hunk.new_start + 1
        } else {
            0
        };
        let new_lines = if self.new_exists { hunk.new_len } else { 0 };

        let old_raw = decode_status_path(&self.old_path);
        let new_raw = decode_status_path(&self.path);
        let old_header = patch_path_bytes("a/", &old_raw);
        let new_header = patch_path_bytes("b/", &new_raw);
        let old_mode = self.old_mode.unwrap_or(0o100644);
        let new_mode = self.new_mode.unwrap_or(0o100644);

        let mut patch = String::new();
        patch.push_str(&format!("diff --git {old_header} {new_header}\n"));
        if !self.old_exists && self.new_exists {
            patch.push_str(&format!("new file mode {new_mode:06o}\n"));
        } else if self.old_exists && !self.new_exists {
            patch.push_str(&format!("deleted file mode {old_mode:06o}\n"));
        } else if self.old_exists && self.new_exists && old_mode != new_mode {
            // A content hunk that also changes the executable bit must carry
            // both modes or `git apply` leaves the mode behind.
            patch.push_str(&format!(
                "old mode {old_mode:06o}\nnew mode {new_mode:06o}\n"
            ));
        }
        let old_name = if self.old_exists {
            old_header
        } else {
            "/dev/null".to_string()
        };
        let new_name = if self.new_exists {
            new_header
        } else {
            "/dev/null".to_string()
        };
        patch.push_str(&format!("--- {old_name}\n+++ {new_name}\n"));
        patch.push_str(&format!(
            "@@ -{old_start},{old_lines} +{new_start},{new_lines} @@\n"
        ));
        let old_last = self.old_lines.len();
        let new_last = self.new_lines.len();
        for row in &self.rows[hunk.first_row..hunk.last_row] {
            let old_is_last = row.old_line == Some(old_last);
            let new_is_last = row.new_line == Some(new_last);
            match row.kind {
                DiffRowKind::Context => {
                    let text = row.old_text.as_deref().unwrap_or("");
                    // A shared last line lacking a final newline needs one
                    // marker, not one per side.
                    let no_newline = (old_is_last && !self.old_ends_with_newline)
                        || (new_is_last && !self.new_ends_with_newline);
                    push_patch_line(&mut patch, ' ', text, no_newline, self.new_crlf);
                }
                DiffRowKind::Removed => {
                    push_patch_line(
                        &mut patch,
                        '-',
                        row.old_text.as_deref().unwrap_or(""),
                        old_is_last && !self.old_ends_with_newline,
                        self.old_crlf,
                    );
                }
                DiffRowKind::Added => {
                    push_patch_line(
                        &mut patch,
                        '+',
                        row.new_text.as_deref().unwrap_or(""),
                        new_is_last && !self.new_ends_with_newline,
                        self.new_crlf,
                    );
                }
                DiffRowKind::Modified => {
                    push_patch_line(
                        &mut patch,
                        '-',
                        row.old_text.as_deref().unwrap_or(""),
                        old_is_last && !self.old_ends_with_newline,
                        self.old_crlf,
                    );
                    push_patch_line(
                        &mut patch,
                        '+',
                        row.new_text.as_deref().unwrap_or(""),
                        new_is_last && !self.new_ends_with_newline,
                        self.new_crlf,
                    );
                }
            }
        }
        Ok(patch)
    }

    /// Whether `bytes` are still exactly the working-tree content this diff was
    /// computed from. Used to refuse a stale revert instead of clobbering edits.
    pub fn worktree_matches(&self, bytes: &[u8]) -> bool {
        match decode_text(bytes) {
            Some(decoded) => {
                // Line text is compared after normalisation, but a change of
                // line ending or BOM alone is still a change: a revert would
                // silently rewrite the user's encoding back to the stale one.
                decoded.lines == self.new_lines
                    && decoded.ends_with_newline == self.new_ends_with_newline
                    && decoded.crlf == self.new_crlf
                    && decoded.bom == self.new_bom
            }
            None => false,
        }
    }
}

/// Unified patch text for one whole-file [`FileDiff`].
///
/// The 1.0 shell renders diffs with a patch-based viewer, while hunk actions
/// are driven by this `FileDiff`. Generating the display patch from the same
/// model keeps a hunk's viewer index equal to its index in
/// [`FileDiff::hunks`], and gives added, deleted and renamed files the same
/// view Git would produce. Returns `None` when there is nothing to show
/// (unchanged, binary, or truncated) so callers can pick their own message.
pub fn unified_patch(diff: &FileDiff) -> Option<String> {
    render_patch(diff, false)
}

/// Same hunk boundaries and ordering as the actionable patch, including the
/// unchanged source between hunks so a viewer can expand it without I/O.
pub fn full_context_patch(diff: &FileDiff) -> Option<String> {
    render_patch(diff, true)
}

fn render_patch(diff: &FileDiff, full: bool) -> Option<String> {
    if diff.binary || diff.truncated || diff.hunks.is_empty() {
        return None;
    }
    let old_name = if diff.old_exists {
        patch_path_bytes("a/", &decode_status_path(&diff.old_path))
    } else {
        "/dev/null".to_string()
    };
    let new_name = if diff.new_exists {
        patch_path_bytes("b/", &decode_status_path(&diff.path))
    } else {
        "/dev/null".to_string()
    };

    let mut patch = String::new();
    // A plain `---`/`+++` pair is enough for the viewer's parser and avoids
    // the ambiguity a `diff --git` line has for paths containing spaces.
    patch.push_str(&format!("--- {old_name}\n+++ {new_name}\n"));
    for (index, hunk) in diff.hunks.iter().enumerate() {
        let start = if full && index == 0 {
            0
        } else {
            hunk.first_row()
        };
        let end = if full {
            diff.hunks
                .get(index + 1)
                .map_or(diff.rows.len(), DiffHunk::first_row)
        } else {
            hunk.last_row()
        };
        let rows = diff.rows.get(start..end).filter(|rows| !rows.is_empty())?;
        let mut body = String::new();
        let mut old_lines = 0usize;
        let mut new_lines = 0usize;
        for row in rows {
            match row.kind {
                DiffRowKind::Context => {
                    let text = row.old_text.as_deref().or(row.new_text.as_deref())?;
                    body.push(' ');
                    body.push_str(text);
                    body.push('\n');
                    old_lines += 1;
                    new_lines += 1;
                }
                DiffRowKind::Removed => {
                    let text = row.old_text.as_deref()?;
                    body.push('-');
                    body.push_str(text);
                    body.push('\n');
                    old_lines += 1;
                }
                DiffRowKind::Added => {
                    let text = row.new_text.as_deref()?;
                    body.push('+');
                    body.push_str(text);
                    body.push('\n');
                    new_lines += 1;
                }
                DiffRowKind::Modified => {
                    let old = row.old_text.as_deref()?;
                    let new = row.new_text.as_deref()?;
                    body.push('-');
                    body.push_str(old);
                    body.push('\n');
                    body.push('+');
                    body.push_str(new);
                    body.push('\n');
                    old_lines += 1;
                    new_lines += 1;
                }
            }
        }
        // A side that does not exist names line zero, matching `git diff`'s
        // `-0,0` / `+0,0` convention; a present side is one-based.
        let old_start = if diff.old_exists {
            rows[0].old_pos + 1
        } else {
            0
        };
        let new_start = if diff.new_exists {
            rows[0].new_pos + 1
        } else {
            0
        };
        patch.push_str(&format!(
            "@@ -{old_start},{old_lines} +{new_start},{new_lines} @@\n"
        ));
        patch.push_str(&body);
    }
    Some(patch)
}

#[cfg(test)]
mod unified_patch_tests {
    use super::*;

    fn patch(old: Option<&[u8]>, new: Option<&[u8]>) -> Option<String> {
        let diff = FileDiff::build("src/a.txt", "src/a.txt", false, old, new, false);
        unified_patch(&diff)
    }

    #[test]
    fn a_modified_line_becomes_a_delete_plus_insert() {
        let patch = patch(Some(b"keep\nold\n"), Some(b"keep\nnew\n")).unwrap();
        assert!(patch.contains("--- a/src/a.txt"), "{patch}");
        assert!(patch.contains("+++ b/src/a.txt"), "{patch}");
        assert!(patch.contains("@@ -1,2 +1,2 @@"), "{patch}");
        assert!(patch.contains(" keep\n-old\n+new\n"), "{patch}");
    }

    #[test]
    fn an_added_file_has_no_original_side() {
        let patch = patch(None, Some(b"one\ntwo\n")).unwrap();
        assert!(patch.contains("--- /dev/null"), "{patch}");
        assert!(patch.contains("+++ b/src/a.txt"), "{patch}");
        assert!(patch.contains("@@ -0,0 +1,2 @@"), "{patch}");
        assert!(patch.contains("+one\n+two\n"), "{patch}");
    }

    #[test]
    fn a_deleted_file_has_no_modified_side() {
        let patch = patch(Some(b"one\ntwo\n"), None).unwrap();
        assert!(patch.contains("--- a/src/a.txt"), "{patch}");
        assert!(patch.contains("+++ /dev/null"), "{patch}");
        assert!(patch.contains("@@ -1,2 +0,0 @@"), "{patch}");
        assert!(patch.contains("-one\n-two\n"), "{patch}");
    }

    #[test]
    fn separated_edits_produce_separate_hunks_with_context() {
        let old: String = (1..=20).map(|line| format!("line {line}\n")).collect();
        let mut new = old.clone();
        new = new.replace("line 2\n", "LINE 2\n");
        new = new.replace("line 18\n", "LINE 18\n");
        let patch = patch(Some(old.as_bytes()), Some(new.as_bytes())).unwrap();
        assert_eq!(patch.matches("@@ -").count(), 2, "{patch}");
        assert!(
            patch.contains(" line 1\n-line 2\n+LINE 2\n line 3\n"),
            "{patch}"
        );
    }

    #[test]
    fn only_touching_three_line_context_windows_merge() {
        let old: String = (1..=25).map(|n| format!("line {n}\n")).collect();
        for (gap, expected) in [(6, 1), (7, 2), (12, 2)] {
            let second = 5 + gap + 1;
            let new = old
                .replace("line 5\n", "first\n")
                .replace(&format!("line {second}\n"), "second\n");
            let patch = patch(Some(old.as_bytes()), Some(new.as_bytes())).unwrap();
            assert_eq!(
                patch.matches("@@ -").count(),
                expected,
                "gap {gap}: {patch}"
            );
        }
    }

    #[test]
    fn an_unchanged_or_binary_file_has_no_patch() {
        assert!(patch(Some(b"same\n"), Some(b"same\n")).is_none());
        assert!(patch(Some(&[0xff, 0x00, 0xfe]), Some(&[0xff, 0x00, 0xfe])).is_none());
    }

    #[test]
    fn a_file_comparison_patch_names_the_left_and_right_sides() {
        let diff = FileDiff::compare(
            "src/right.rs",
            "src/left.rs",
            Some(b"left\n"),
            Some(b"right\n"),
            false,
        );
        let patch = unified_patch(&diff).unwrap();
        assert!(
            patch.starts_with("--- a/src/left.rs\n+++ b/src/right.rs\n"),
            "{patch}"
        );
    }
}

#[derive(Default)]
struct DecodedText {
    lines: Vec<String>,
    ends_with_newline: bool,
    crlf: bool,
    bom: bool,
}

#[derive(Debug)]
enum RawSide {
    Missing,
    Data(Vec<u8>),
    TooLarge,
}

/// Decode UTF-8 text, normalising CRLF for comparison/display. Returns `None`
/// for binary or non-UTF-8 content.
fn decode_text(bytes: &[u8]) -> Option<DecodedText> {
    if bytes.contains(&0) {
        return None;
    }
    let (bom, body) = match bytes.strip_prefix(UTF8_BOM) {
        Some(body) => (true, body),
        None => (false, bytes),
    };
    let text = std::str::from_utf8(body).ok()?;
    let crlf = text.contains("\r\n");
    let normalized = if crlf {
        text.replace("\r\n", "\n")
    } else {
        text.to_string()
    };
    let ends_with_newline = normalized.ends_with('\n');
    let lines = if normalized.is_empty() {
        Vec::new()
    } else {
        let body = if ends_with_newline {
            &normalized[..normalized.len() - 1]
        } else {
            normalized.as_str()
        };
        body.split('\n').map(str::to_string).collect()
    };
    Some(DecodedText {
        lines,
        ends_with_newline,
        crlf,
        bom,
    })
}

fn encode_lines(lines: &[String], ends_with_newline: bool, crlf: bool, bom: bool) -> Vec<u8> {
    let mut text = lines.join("\n");
    if ends_with_newline {
        text.push('\n');
    }
    if crlf {
        text = text.replace('\n', "\r\n");
    }
    let mut bytes = Vec::with_capacity(text.len() + if bom { 3 } else { 0 });
    if bom {
        bytes.extend_from_slice(UTF8_BOM);
    }
    bytes.extend_from_slice(text.as_bytes());
    bytes
}

#[derive(Clone, Copy)]
enum LineOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

/// Above this many table cells, fall back to the bounded greedy matcher
/// instead of allocating an LCS table.
const LCS_CELL_LIMIT: usize = 4_000_000;

/// Line diff. Trimming the common prefix/suffix first is what keeps a
/// whitespace-only edit from shifting the alignment of the untouched lines
/// below it; the exact LCS then treats "empty" and "one space" as a change on
/// the same line instead of inserting the next line to find a match.
fn diff_line_ops<T: PartialEq>(old: &[T], new: &[T]) -> Vec<LineOp> {
    let mut prefix = 0usize;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut old_end = old.len();
    let mut new_end = new.len();
    while old_end > prefix && new_end > prefix && old[old_end - 1] == new[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }

    let mut ops = Vec::with_capacity(old.len().max(new.len()));
    for index in 0..prefix {
        ops.push(LineOp::Equal(index, index));
    }
    let middle_old = &old[prefix..old_end];
    let middle_new = &new[prefix..new_end];
    if middle_old.len().saturating_mul(middle_new.len()) <= LCS_CELL_LIMIT {
        lcs_line_ops(middle_old, middle_new, prefix, &mut ops);
    } else {
        greedy_line_ops(middle_old, middle_new, prefix, &mut ops);
    }
    for offset in 0..(old.len() - old_end) {
        ops.push(LineOp::Equal(old_end + offset, new_end + offset));
    }
    ops
}

/// Exact LCS alignment for the changed middle of a file. The caller has
/// already removed the common prefix/suffix, so this table only covers lines
/// that actually differ.
fn lcs_line_ops<T: PartialEq>(old: &[T], new: &[T], offset: usize, ops: &mut Vec<LineOp>) {
    let rows = old.len();
    let columns = new.len();
    if rows == 0 || columns == 0 {
        for index in 0..rows {
            ops.push(LineOp::Delete(offset + index));
        }
        for index in 0..columns {
            ops.push(LineOp::Insert(offset + index));
        }
        return;
    }
    let width = columns + 1;
    let mut table = vec![0u32; (rows + 1) * width];
    for i in (0..rows).rev() {
        for j in (0..columns).rev() {
            table[i * width + j] = if old[i] == new[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let mut i = 0usize;
    let mut j = 0usize;
    while i < rows && j < columns {
        if old[i] == new[j] {
            ops.push(LineOp::Equal(offset + i, offset + j));
            i += 1;
            j += 1;
        } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
            ops.push(LineOp::Delete(offset + i));
            i += 1;
        } else {
            ops.push(LineOp::Insert(offset + j));
            j += 1;
        }
    }
    while i < rows {
        ops.push(LineOp::Delete(offset + i));
        i += 1;
    }
    while j < columns {
        ops.push(LineOp::Insert(offset + j));
        j += 1;
    }
}

/// Bounded look-ahead matcher used when the changed region is too large for an
/// exact table. It keeps huge rewrites responsive while still matching nearby
/// lines better than treating the whole region as replaced.
fn greedy_line_ops<T: PartialEq>(old: &[T], new: &[T], offset: usize, ops: &mut Vec<LineOp>) {
    const WINDOW: usize = 64;
    let mut i = 0usize;
    let mut j = 0usize;
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            ops.push(LineOp::Equal(offset + i, offset + j));
            i += 1;
            j += 1;
            continue;
        }
        let mut insert = None;
        for k in 1..=WINDOW.min(new.len() - j - 1) {
            if new[j + k] == old[i] {
                insert = Some(k);
                break;
            }
        }
        let mut delete = None;
        for k in 1..=WINDOW.min(old.len() - i - 1) {
            if old[i + k] == new[j] {
                delete = Some(k);
                break;
            }
        }
        match (insert, delete) {
            (Some(a), Some(b)) if a <= b => {
                for _ in 0..a {
                    ops.push(LineOp::Insert(offset + j));
                    j += 1;
                }
            }
            (Some(_), Some(b)) => {
                for _ in 0..b {
                    ops.push(LineOp::Delete(offset + i));
                    i += 1;
                }
            }
            (Some(a), None) => {
                for _ in 0..a {
                    ops.push(LineOp::Insert(offset + j));
                    j += 1;
                }
            }
            (None, Some(b)) => {
                for _ in 0..b {
                    ops.push(LineOp::Delete(offset + i));
                    i += 1;
                }
            }
            (None, None) => {
                ops.push(LineOp::Delete(offset + i));
                ops.push(LineOp::Insert(offset + j));
                i += 1;
                j += 1;
            }
        }
    }
    while i < old.len() {
        ops.push(LineOp::Delete(offset + i));
        i += 1;
    }
    while j < new.len() {
        ops.push(LineOp::Insert(offset + j));
        j += 1;
    }
}

/// What a line looks like next to the baseline it is compared with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

/// One line a quick-diff gutter decorates.
///
/// `line` is 1-based and always refers to the *current* text. A deletion has no
/// line of its own, so it marks the line the deletion sits after (`1` at the
/// top of the file), which is where a unified diff puts a `+n,0` hunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineChange {
    pub line: usize,
    pub kind: ChangeKind,
}

/// Lines of `text`, with `\r` stripped so a CRLF buffer and its LF baseline
/// compare equal.
fn text_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    body.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

/// Which lines of `new` differ from `old`.
///
/// This is the in-process half of the quick-diff gutter: the caller fetches the
/// baseline text once (the index copy of the file) and this compares it against
/// the buffer. No `git diff` subprocess is involved, so it is cheap enough to
/// run wherever the buffer or the baseline changed.
pub fn changed_lines(old: &str, new: &str) -> Vec<LineChange> {
    let old_lines = text_lines(old);
    let new_lines = text_lines(new);
    let ops = diff_line_ops(&old_lines, &new_lines);
    let mut changes = Vec::new();
    let mut index = 0usize;
    while index < ops.len() {
        if matches!(ops[index], LineOp::Equal(..)) {
            index += 1;
            continue;
        }
        let mut deleted = 0usize;
        let mut inserted: Vec<usize> = Vec::new();
        while index < ops.len() {
            match ops[index] {
                LineOp::Equal(..) => break,
                LineOp::Delete(_) => deleted += 1,
                LineOp::Insert(new_index) => inserted.push(new_index),
            }
            index += 1;
        }
        if inserted.is_empty() {
            // The block only removed lines: decorate the line they sat after,
            // matching where a `+n,0` hunk anchors. `ops[index]` is the first
            // Equal after the block, whose new index is that line (0-based).
            let anchor = match ops.get(index) {
                Some(LineOp::Equal(_, new_index)) => *new_index,
                _ => new_lines.len(),
            };
            changes.push(LineChange {
                line: anchor.max(1),
                kind: ChangeKind::Deleted,
            });
            continue;
        }
        let kind = if deleted == 0 {
            ChangeKind::Added
        } else {
            ChangeKind::Modified
        };
        for new_index in inserted {
            changes.push(LineChange {
                line: new_index + 1,
                kind,
            });
        }
    }
    changes.sort_by_key(|change| change.line);
    changes.dedup_by_key(|change| change.line);
    changes
}

fn count_diff_rows(rows: &[DiffRow]) -> (usize, usize) {
    let mut additions = 0usize;
    let mut deletions = 0usize;
    for row in rows {
        match row.kind {
            DiffRowKind::Added => additions += 1,
            DiffRowKind::Removed => deletions += 1,
            DiffRowKind::Modified => {
                additions += 1;
                deletions += 1;
            }
            DiffRowKind::Context => {}
        }
    }
    (additions, deletions)
}

#[derive(Clone, Copy)]
enum BlockAlign {
    Pair(usize, usize),
    Delete(usize),
    Insert(usize),
}

/// Score used to pair changed lines inside one hunk. Whitespace-only lines
/// pair with each other, never with a content line; content lines pair with
/// content lines even when most of the text changed.
fn line_pair_score(old: &str, new: &str) -> f32 {
    let old_whitespace = old.chars().all(char::is_whitespace);
    let new_whitespace = new.chars().all(char::is_whitespace);
    match (old_whitespace, new_whitespace) {
        (true, true) => 4.0,
        (true, false) | (false, true) => -4.0,
        (false, false) => {
            let old_len = old.chars().count();
            let new_len = new.chars().count();
            let min_len = old_len.min(new_len);
            let max_len = old_len.max(new_len).max(1);
            let prefix = old
                .chars()
                .zip(new.chars())
                .take_while(|(left, right)| left == right)
                .count();
            let suffix = old
                .chars()
                .rev()
                .zip(new.chars().rev())
                .take_while(|(left, right)| left == right)
                .count();
            let common = (prefix + suffix).min(min_len);
            1.0 + common as f32 / max_len as f32
        }
    }
}

/// Order-preserving alignment of the deleted and inserted lines in one change
/// block. This is what makes "insert a content line, then add a space to the
/// blank line below it" pair the two blank lines instead of pairing the blank
/// line with the inserted content.
fn align_change_block(
    old: &[String],
    new: &[String],
    deletes: &[usize],
    inserts: &[usize],
) -> Vec<BlockAlign> {
    const ALIGN_CELL_LIMIT: usize = 4096;
    let rows = deletes.len();
    let columns = inserts.len();
    if rows == 0 {
        return (0..columns).map(BlockAlign::Insert).collect();
    }
    if columns == 0 {
        return (0..rows).map(BlockAlign::Delete).collect();
    }
    if rows.saturating_mul(columns) > ALIGN_CELL_LIMIT {
        let mut alignment = Vec::with_capacity(rows.max(columns));
        for index in 0..rows.min(columns) {
            alignment.push(BlockAlign::Pair(index, index));
        }
        for index in columns..rows {
            alignment.push(BlockAlign::Delete(index));
        }
        for index in rows..columns {
            alignment.push(BlockAlign::Insert(index));
        }
        return alignment;
    }

    let width = columns + 1;
    let mut scores = vec![0f32; (rows + 1) * width];
    let mut choices = vec![0u8; (rows + 1) * width];
    for i in 1..=rows {
        for j in 1..=columns {
            let pair = scores[(i - 1) * width + j - 1]
                + line_pair_score(&old[deletes[i - 1]], &new[inserts[j - 1]]);
            let delete = scores[(i - 1) * width + j];
            let insert = scores[i * width + j - 1];
            let (score, choice) = if pair >= delete && pair >= insert {
                (pair, 0u8)
            } else if delete >= insert {
                (delete, 1u8)
            } else {
                (insert, 2u8)
            };
            scores[i * width + j] = score;
            choices[i * width + j] = choice;
        }
    }

    let mut alignment = Vec::with_capacity(rows + columns);
    let (mut i, mut j) = (rows, columns);
    while i > 0 || j > 0 {
        if i > 0 && j > 0 {
            match choices[i * width + j] {
                0 => {
                    alignment.push(BlockAlign::Pair(i - 1, j - 1));
                    i -= 1;
                    j -= 1;
                    continue;
                }
                1 => {
                    alignment.push(BlockAlign::Delete(i - 1));
                    i -= 1;
                    continue;
                }
                _ => {
                    alignment.push(BlockAlign::Insert(j - 1));
                    j -= 1;
                    continue;
                }
            }
        }
        if i > 0 {
            alignment.push(BlockAlign::Delete(i - 1));
            i -= 1;
        } else {
            alignment.push(BlockAlign::Insert(j - 1));
            j -= 1;
        }
    }
    alignment.reverse();
    alignment
}

fn build_aligned_diff(old: &[String], new: &[String]) -> (Vec<DiffRow>, Vec<DiffHunk>) {
    let ops = diff_line_ops(old, new);
    let mut rows: Vec<DiffRow> = Vec::new();
    let mut old_cursor = 0usize;
    let mut new_cursor = 0usize;
    let mut op_index = 0usize;
    while op_index < ops.len() {
        match ops[op_index] {
            LineOp::Equal(o, n) => {
                rows.push(DiffRow {
                    kind: DiffRowKind::Context,
                    old_line: Some(o + 1),
                    new_line: Some(n + 1),
                    old_text: Some(old[o].clone()),
                    new_text: Some(new[n].clone()),
                    old_pos: o,
                    new_pos: n,
                });
                old_cursor = o + 1;
                new_cursor = n + 1;
                op_index += 1;
            }
            _ => {
                let mut deletes = Vec::new();
                let mut inserts = Vec::new();
                while op_index < ops.len() && !matches!(ops[op_index], LineOp::Equal(..)) {
                    match ops[op_index] {
                        LineOp::Delete(o) => deletes.push(o),
                        LineOp::Insert(n) => inserts.push(n),
                        LineOp::Equal(..) => unreachable!(),
                    }
                    op_index += 1;
                }
                let block_old_start = deletes.first().copied().unwrap_or(old_cursor);
                let block_new_start = inserts.first().copied().unwrap_or(new_cursor);
                let alignment = align_change_block(old, new, &deletes, &inserts);
                let mut block_old_cursor = block_old_start;
                let mut block_new_cursor = block_new_start;
                for step in alignment {
                    match step {
                        BlockAlign::Pair(delete, insert) => {
                            let o = deletes[delete];
                            let n = inserts[insert];
                            rows.push(DiffRow {
                                kind: DiffRowKind::Modified,
                                old_line: Some(o + 1),
                                new_line: Some(n + 1),
                                old_text: Some(old[o].clone()),
                                new_text: Some(new[n].clone()),
                                old_pos: o,
                                new_pos: n,
                            });
                            block_old_cursor = o + 1;
                            block_new_cursor = n + 1;
                        }
                        BlockAlign::Delete(delete) => {
                            let o = deletes[delete];
                            rows.push(DiffRow {
                                kind: DiffRowKind::Removed,
                                old_line: Some(o + 1),
                                new_line: None,
                                old_text: Some(old[o].clone()),
                                new_text: None,
                                old_pos: o,
                                new_pos: block_new_cursor,
                            });
                            block_old_cursor = o + 1;
                        }
                        BlockAlign::Insert(insert) => {
                            let n = inserts[insert];
                            rows.push(DiffRow {
                                kind: DiffRowKind::Added,
                                old_line: None,
                                new_line: Some(n + 1),
                                old_text: None,
                                new_text: Some(new[n].clone()),
                                old_pos: block_old_cursor,
                                new_pos: n,
                            });
                            block_new_cursor = n + 1;
                        }
                    }
                }
                old_cursor = block_old_cursor;
                new_cursor = block_new_cursor;
            }
        }
    }

    let changed: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.kind != DiffRowKind::Context)
        .map(|(index, _)| index)
        .collect();
    let mut hunks = Vec::new();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for &row in &changed {
        let start = row.saturating_sub(CONTEXT_LINES);
        let end = (row + 1 + CONTEXT_LINES).min(rows.len());
        match ranges.last_mut() {
            // Both half-open ranges already include their context. Git
            // merges them only when those expanded ranges touch or overlap.
            Some(last) if start <= last.1 => {
                last.1 = last.1.max(end);
            }
            _ => ranges.push((start, end)),
        }
    }
    for (start, end) in ranges {
        let first = &rows[start];
        let last = &rows[end - 1];
        let old_start = first.old_pos;
        let old_end = last.old_pos + usize::from(last.consumes_old());
        let new_start = first.new_pos;
        let new_end = last.new_pos + usize::from(last.consumes_new());
        let first_change_row = changed[changed.partition_point(|&row| row < start)];
        let change_rows = (start..end)
            .filter(|&row| rows[row].kind != DiffRowKind::Context)
            .count();
        hunks.push(DiffHunk {
            old_start,
            old_len: old_end.saturating_sub(old_start),
            new_start,
            new_len: new_end.saturating_sub(new_start),
            first_row: start,
            last_row: end,
            first_change_row,
            change_rows,
        });
    }
    (rows, hunks)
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
        let truncated = bytes.len() > FILE_LIMIT;
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(FILE_LIMIT)]).to_string();
        Ok(GitDiff {
            path: path.to_string(),
            staged,
            text,
            binary,
            truncated,
        })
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
        let truncated = matches!(old, RawSide::TooLarge) || matches!(new, RawSide::TooLarge);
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
            truncated,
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

    fn read_blob(&self, revision: Option<&str>, path: &[u8]) -> Result<RawSide, GitError> {
        let root = self.root.to_string_lossy();
        let command = cob_gitcmd::show_file_bytes(&root, revision, path, PathPlatform::host())
            .map_err(|error| GitError::new(error.to_string()))?;
        match self.run_command_bytes(&command) {
            Ok(bytes) if bytes.len() > FILE_LIMIT => Ok(RawSide::TooLarge),
            Ok(bytes) => Ok(RawSide::Data(bytes)),
            Err(error) if blob_side_missing(&error) => Ok(RawSide::Missing),
            Err(error) => Err(error),
        }
    }

    /// Reject a path that resolves outside the working tree. `check_rel` is a
    /// lexical check; a symlinked directory or file inside the repository
    /// would otherwise make `root.join(path)` read or write anywhere.
    fn check_escape(&self, path: &[u8]) -> Result<(), GitError> {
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

    fn read_worktree(&self, path: &[u8]) -> Result<RawSide, GitError> {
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
        if metadata.len() > FILE_LIMIT as u64 {
            return Ok(RawSide::TooLarge);
        }
        let mut file = fs::File::open(&target).map_err(|error| worktree_read_error(path, error))?;
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.read_to_end(&mut bytes)
            .map_err(|error| worktree_read_error(path, error))?;
        if bytes.len() > FILE_LIMIT {
            return Ok(RawSide::TooLarge);
        }
        Ok(RawSide::Data(bytes))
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

    pub fn branches(&self) -> Result<Vec<String>, GitError> {
        let root = self.root.to_string_lossy();
        let output = self.run_command(&cob_gitcmd::branch_list(&root))?;
        Ok(parse_branches(&output))
    }

    pub fn switch_branch(&self, branch: &str) -> Result<(), GitError> {
        let root = self.root.to_string_lossy();
        let command =
            cob_gitcmd::switch(&root, branch).map_err(|error| GitError::new(error.to_string()))?;
        self.run_command(&command).map(|_| ())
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

    pub fn stash_list(&self) -> Result<Vec<GitStash>, GitError> {
        let output = self.run(&["stash", "list", "--format=%H%x09%gd%x09%ci%x09%gs"])?;
        Ok(parse_stash_list(&output))
    }

    /// The current `stash@{n}` for `commit`. Stash positions shift whenever an
    /// entry is added or dropped, so the commit is the only stable identity.
    fn stash_reference(&self, commit: &str) -> Result<String, GitError> {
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
    /// binary, or exceeds the diff limit; the caller shows no marks then.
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
            RawSide::Missing | RawSide::TooLarge => Ok(None),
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
            .arg(format!("diff.context={MAX_DIFF_LINES}"))
            .args(args);
        let child = command
            .spawn()
            .map_err(|error| GitError::io(format!("git not available: {error}")))?;
        let output = wait_with_output_limit(child, None, COMMAND_TIMEOUT, FILE_LIMIT as u64 + 1)?;
        if !output.status.success() {
            return Err(git_failure(&output));
        }
        if output.stdout.len() > FILE_LIMIT {
            return self.run(args);
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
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

/// Parse `git diff` output into hunks bound to `path` and `staged`.
pub fn parse_hunks(path: &str, staged: bool, text: &str) -> Vec<GitHunk> {
    let mut hunks = Vec::new();
    let mut current: Option<GitHunk> = None;
    for line in text.lines() {
        if line.starts_with("@@") {
            if let Some(hunk) = current.take() {
                hunks.push(hunk);
            }
            let (old_start, old_lines, new_start, new_lines) = parse_hunk_range(line);
            current = Some(GitHunk {
                path: path.to_string(),
                staged,
                header: line.to_string(),
                old_start,
                old_lines,
                new_start,
                new_lines,
                body: String::new(),
            });
        } else if let Some(hunk) = current.as_mut()
            && (line.starts_with(' ')
                || line.starts_with('+')
                || line.starts_with('-')
                || line.starts_with('\\'))
        {
            hunk.body.push_str(line);
            hunk.body.push('\n');
        }
    }
    if let Some(hunk) = current {
        hunks.push(hunk);
    }
    hunks
}

fn parse_hunk_range(header: &str) -> (usize, usize, usize, usize) {
    let mut old_start = 0;
    let mut old_lines = 1;
    let mut new_start = 0;
    let mut new_lines = 1;
    for token in header.split_whitespace() {
        if let Some(value) = token.strip_prefix('-') {
            let (start, count) = parse_range(value);
            old_start = start;
            old_lines = count;
        } else if let Some(value) = token.strip_prefix('+') {
            let (start, count) = parse_range(value);
            new_start = start;
            new_lines = count;
        }
    }
    (old_start, old_lines, new_start, new_lines)
}

fn parse_range(value: &str) -> (usize, usize) {
    match value.split_once(',') {
        Some((start, count)) => (start.parse().unwrap_or(0), count.parse().unwrap_or(1)),
        None => (value.parse().unwrap_or(0), 1),
    }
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

#[cfg(test)]
mod quick_diff_tests {
    use super::*;

    fn changes(old: &str, new: &str) -> Vec<LineChange> {
        changed_lines(old, new)
    }

    #[test]
    fn identical_text_has_no_changes() {
        assert!(changes("a\nb\n", "a\nb\n").is_empty());
        assert!(changes("", "").is_empty());
    }

    #[test]
    fn a_modified_line_marks_its_current_line() {
        assert_eq!(
            changes("a\nb\nc\n", "a\nB\nc\n"),
            vec![LineChange {
                line: 2,
                kind: ChangeKind::Modified,
            }]
        );
    }

    #[test]
    fn inserted_lines_are_added() {
        assert_eq!(
            changes("a\nc\n", "a\nb\nc\n"),
            vec![LineChange {
                line: 2,
                kind: ChangeKind::Added,
            }]
        );
        assert_eq!(
            changes("a\n", "a\nb\n"),
            vec![LineChange {
                line: 2,
                kind: ChangeKind::Added,
            }]
        );
    }

    /// A deletion has no line of its own, so it decorates the line it sat
    /// after, which is where a `+n,0` hunk anchors.
    #[test]
    fn a_deleted_line_marks_the_line_it_sat_after() {
        assert_eq!(
            changes("a\nb\nc\n", "a\nc\n"),
            vec![LineChange {
                line: 1,
                kind: ChangeKind::Deleted,
            }]
        );
        assert_eq!(
            changes("a\nb\n", "b\n"),
            vec![LineChange {
                line: 1,
                kind: ChangeKind::Deleted,
            }]
        );
        assert_eq!(
            changes("a\nb\n", "a\n"),
            vec![LineChange {
                line: 1,
                kind: ChangeKind::Deleted,
            }]
        );
    }

    #[test]
    fn a_replaced_block_marks_every_new_line() {
        assert_eq!(
            changes("a\nb\nc\n", "a\nx\ny\n"),
            vec![
                LineChange {
                    line: 2,
                    kind: ChangeKind::Modified,
                },
                LineChange {
                    line: 3,
                    kind: ChangeKind::Modified,
                },
            ]
        );
    }

    /// The editor keeps a CRLF buffer as CRLF; the index copy is normalised.
    #[test]
    fn crlf_and_lf_buffers_compare_equal() {
        assert!(changes("a\nb\n", "a\r\nb\r\n").is_empty());
    }

    #[test]
    fn a_new_file_marks_every_line_added() {
        assert_eq!(
            changes("", "a\nb\n"),
            vec![
                LineChange {
                    line: 1,
                    kind: ChangeKind::Added,
                },
                LineChange {
                    line: 2,
                    kind: ChangeKind::Added,
                },
            ]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_repo(name: &str) -> Option<(PathBuf, GitRepo)> {
        let dir = std::env::temp_dir().join(format!(
            "cob-git-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap_or_else(|error| {
            panic!("cannot create {}: {error}", dir.display());
        });
        let run = |args: &[&str]| {
            let output = git_command()
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap_or_else(|error| panic!("cannot run git {args:?}: {error}"));
            output.status.success()
        };
        assert!(
            run(&["init"]) || run(&["init", "-b", "main"]),
            "git init failed in {}",
            dir.display()
        );
        assert!(run(&["config", "user.email", "test@example.com"]));
        assert!(run(&["config", "user.name", "Test"]));
        assert!(run(&["config", "core.autocrlf", "false"]));
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        assert!(run(&["add", "a.txt"]));
        assert!(run(&["commit", "-m", "initial"]));
        let repo = GitRepo::new(&dir).unwrap_or_else(|error| {
            panic!("cannot open {}: {error}", dir.display());
        });
        Some((dir, repo))
    }

    /// An initialised repository whose branch has no commit yet.
    fn temp_repo_unborn(name: &str) -> Option<(PathBuf, GitRepo)> {
        let dir = std::env::temp_dir().join(format!(
            "cob-git-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap_or_else(|error| {
            panic!("cannot create {}: {error}", dir.display());
        });
        let run = |args: &[&str]| {
            let output = git_command()
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap_or_else(|error| panic!("cannot run git {args:?}: {error}"));
            output.status.success()
        };
        assert!(
            run(&["init"]) || run(&["init", "-b", "main"]),
            "git init failed in {}",
            dir.display()
        );
        assert!(run(&["config", "user.email", "test@example.com"]));
        assert!(run(&["config", "user.name", "Test"]));
        let repo = GitRepo::new(&dir).unwrap_or_else(|error| {
            panic!("cannot open {}: {error}", dir.display());
        });
        Some((dir, repo))
    }

    #[test]
    fn unstage_all_works_before_the_first_commit() {
        let Some((dir, repo)) = temp_repo_unborn("unborn") else {
            return;
        };
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        assert!(
            repo.status()
                .unwrap()
                .files
                .iter()
                .any(|file| file.path == "a.txt" && file.staged)
        );
        repo.unstage_all().unwrap();
        let status = repo.status().unwrap();
        assert!(
            status
                .files
                .iter()
                .any(|file| file.path == "a.txt" && file.unstaged && !file.staged),
            "the file should be untracked again"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn status_stage_unstage_commit() {
        let Some((dir, repo)) = temp_repo("status") else {
            return;
        };
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        std::fs::write(dir.join("b.txt"), "new\n").unwrap();
        let status = repo.status().unwrap();
        assert!(status.is_repo);
        assert!(!status.files.is_empty());
        assert!(
            status
                .files
                .iter()
                .any(|file| file.path == "a.txt" && file.unstaged)
        );
        repo.stage(&["a.txt".to_string()]).unwrap();
        let staged = repo.status().unwrap();
        assert!(
            staged
                .files
                .iter()
                .any(|file| file.path == "a.txt" && file.staged)
        );
        repo.unstage(&["a.txt".to_string()]).unwrap();
        repo.stage(&["a.txt".to_string(), "b.txt".to_string()])
            .unwrap();
        repo.commit("test commit").unwrap();
        let clean = repo.status().unwrap();
        assert!(clean.files.iter().all(|file| file.path != "b.txt"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn status_labels_separate_untracked_and_conflicted_files() {
        let untracked = parse_file("??", "new.txt", None).unwrap();
        assert_eq!(untracked.label, "U");
        assert_eq!(untracked.kind, "untracked");
        assert!(!untracked.staged);

        let conflicted = parse_file("UU", "both.txt", None).unwrap();
        assert_eq!(conflicted.label, "!");
        assert_eq!(conflicted.kind, "conflict");

        let modified = parse_file(" M", "a.txt", None).unwrap();
        assert_eq!(modified.label, "M");
        assert_eq!(modified.kind, "modified");
        assert!(modified.unstaged && !modified.staged);

        let staged = parse_file("M ", "a.txt", None).unwrap();
        assert_eq!(staged.label, "M");
        assert!(staged.staged && !staged.unstaged);

        let ignored = parse_file("!!", "debug.log", None).unwrap();
        assert_eq!(ignored.label, "I");
        assert_eq!(ignored.kind, "ignored");
    }

    #[test]
    fn status_uses_git_ignore_semantics_instead_of_reading_gitignore() {
        let Some((dir, repo)) = temp_repo("ignored-status") else {
            return;
        };
        std::fs::write(dir.join(".gitignore"), "*.log\n!keep.log\nbuild/\n").unwrap();
        std::fs::write(dir.join("ignored.log"), "ignored\n").unwrap();
        std::fs::write(dir.join("keep.log"), "negated\n").unwrap();
        std::fs::create_dir_all(dir.join("build/deep")).unwrap();
        std::fs::write(dir.join("build/deep/output.bin"), "ignored\n").unwrap();
        std::fs::write(dir.join(".git/info/exclude"), "private.txt\n").unwrap();
        std::fs::write(dir.join("private.txt"), "local exclude\n").unwrap();

        let status = repo.status().unwrap();
        let ignored = status.ignore_set();
        assert!(ignored.is_ignored("ignored.log"));
        assert!(ignored.is_ignored("build"));
        assert!(ignored.is_ignored("build/deep/output.bin"));
        assert!(ignored.is_ignored("private.txt"));
        assert!(!ignored.is_ignored("keep.log"));
        assert!(!ignored.is_ignored("a.txt"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn porcelain_v2_status_keeps_ignored_paths_out_of_changes() {
        let status = parse_status(
            "! build/\n! logs/debug.log\n? keep.log\n",
            std::path::PathBuf::from("."),
        );
        assert_eq!(status.ignored, vec!["build/", "logs/debug.log"]);
        assert_eq!(status.files.len(), 1);
        assert_eq!(status.files[0].path, "keep.log");

        let raw = b"! crates/pkg/target/\0! crates/pkg/ignored.log\0! root.log\0";
        let status = parse_status_bytes_with_prefix(
            raw,
            std::path::PathBuf::from("/repo/crates/pkg"),
            b"crates/pkg/",
        );
        assert_eq!(status.ignored, vec!["target/", "ignored.log"]);
        assert!(status.files.is_empty());
    }

    #[test]
    fn stage_records_a_deleted_file() {
        let Some((dir, repo)) = temp_repo("stage-delete") else {
            return;
        };
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        let status = repo.status().unwrap();
        assert!(
            status
                .files
                .iter()
                .any(|file| file.path == "a.txt" && file.unstaged)
        );
        // `git add -- a.txt` fails for a deletion; `-A` stages it.
        repo.stage(&["a.txt".to_string()]).unwrap();
        let staged = repo.status().unwrap();
        assert!(
            staged
                .files
                .iter()
                .any(|file| file.path == "a.txt" && file.staged && file.index == 'D')
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn status_keeps_utf8_paths_and_escapes_invalid_ones() {
        // `-z` records are NUL-terminated and carry the path bytes directly.
        let status = parse_status_bytes("? 中文.txt\0".as_bytes(), std::path::PathBuf::from("."));
        assert_eq!(status.files.len(), 1);
        assert_eq!(status.files[0].path, "中文.txt");
        assert_eq!(status.files[0].path_bytes(), "中文.txt".as_bytes());

        let raw = b"? bad-\xff-name\0";
        let status = parse_status_bytes(raw, std::path::PathBuf::from("."));
        assert_eq!(status.files.len(), 1);
        // The UI string is valid UTF-8 and shows the escape, not U+FFFD.
        assert_eq!(status.files[0].path, "\"bad-\\377-name\"");
        assert!(!status.files[0].path.contains('\u{fffd}'));
        // Git operations recover the exact bytes.
        assert_eq!(status.files[0].path_bytes(), b"bad-\xff-name");
    }

    #[test]
    fn porcelain_v2_rename_keeps_both_paths() {
        // `<X><score>` is its own field before the tab-separated paths.
        let status = parse_status(
            "2 R. N... 100644 100644 100644 aaaa bbbb R100 new name.txt\told name.txt\n",
            std::path::PathBuf::from("."),
        );
        assert_eq!(status.files.len(), 1);
        assert_eq!(status.files[0].path, "new name.txt");
        assert_eq!(status.files[0].orig_path.as_deref(), Some("old name.txt"));
    }

    #[test]
    fn porcelain_v2_rename_keeps_both_paths_in_the_raw_status() {
        // In the `-z` form the original path is the next NUL-terminated record.
        let status = parse_status_bytes(
            b"2 R. N... 100644 100644 100644 aaaa bbbb R100 new name.txt\0old name.txt\0",
            std::path::PathBuf::from("."),
        );
        assert_eq!(status.files.len(), 1);
        assert_eq!(status.files[0].path, "new name.txt");
        assert_eq!(status.files[0].orig_path.as_deref(), Some("old name.txt"));
    }

    #[test]
    fn a_workspace_prefix_is_stripped_from_raw_status_paths() {
        let status = parse_status_bytes_with_prefix(
            b"1 .M N... 100644 100644 100644 aaaa bbbb crates/pkg/a.txt\0\
              1 .M N... 100644 100644 100644 aaaa bbbb root.txt\0",
            std::path::PathBuf::from("/repo/crates/pkg"),
            b"crates/pkg/",
        );
        assert_eq!(status.files.len(), 1);
        assert_eq!(status.files[0].path, "a.txt");
    }

    #[test]
    fn arg_batches_keeps_each_batch_within_one_command_line() {
        let paths: Vec<Vec<u8>> = (0..10)
            .map(|index| format!("{index}-{}", "x".repeat(5_000)).into_bytes())
            .collect();
        let batches = arg_batches_bytes(&paths);
        assert!(batches.len() >= 3, "the list must be split");
        assert_eq!(
            batches.iter().map(|batch| batch.len()).sum::<usize>(),
            paths.len(),
            "every path appears exactly once"
        );
        for batch in &batches {
            let total: usize = batch.iter().map(|path| path.len() + 3).sum();
            // A single path may exceed the budget; nothing can split it.
            assert!(total <= ARGV_BATCH_BYTES || batch.len() == 1);
        }
    }

    #[test]
    fn a_long_path_list_stages_and_unstages_in_batches() {
        let Some((dir, repo)) = temp_repo("stage-many") else {
            return;
        };
        let mut paths = Vec::new();
        for index in 0..400 {
            let name = format!("f{index:03}-{}.txt", "x".repeat(50));
            std::fs::write(dir.join(&name), "data\n").unwrap();
            paths.push(name);
        }
        let total: usize = paths.iter().map(|path| path.len() + 3).sum();
        assert!(
            total > ARGV_BATCH_BYTES,
            "the fixture must not fit one command line"
        );
        repo.stage(&paths).unwrap();
        let staged = repo
            .status()
            .unwrap()
            .files
            .iter()
            .filter(|file| file.staged && file.index == 'A')
            .count();
        assert_eq!(staged, paths.len(), "every file must be staged");

        repo.unstage(&paths).unwrap();
        assert!(
            repo.status().unwrap().files.iter().all(|file| !file.staged),
            "every file must be unstaged"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stage_accepts_a_non_ascii_path_reported_by_status() {
        let Some((dir, repo)) = temp_repo("stage-unicode") else {
            return;
        };
        std::fs::write(dir.join("中文.txt"), "new\n").unwrap();
        let status = repo.status().unwrap();
        let path = status
            .files
            .iter()
            .find(|file| file.path == "中文.txt")
            .map(|file| file.path.clone())
            .expect("status should report the decoded path");
        repo.stage(&[path]).unwrap();
        assert!(
            repo.status()
                .unwrap()
                .files
                .iter()
                .any(|file| file.path == "中文.txt" && file.staged)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn commit_detail_splits_metadata_message_and_patch() {
        let output = concat!(
            "commit abc1234567890\n",
            "Merge: 1111111 2222222\n",
            "Author:     Test <test@example.com>\n",
            "AuthorDate: Wed Dec 16 23:06:04 2026 +0800\n",
            "Commit:     Test <test@example.com>\n",
            "CommitDate: Wed Dec 16 23:06:04 2026 +0800\n",
            "\n",
            "    subject line\n",
            "\n",
            "    body line\n",
            "\n",
            "diff --git a/a.txt b/a.txt\n",
            "--- a/a.txt\n",
            "+++ b/a.txt\n",
            "@@ -1 +1 @@\n",
            "-one\n",
            "+two\n",
        );
        let detail = parse_commit_detail(output);
        assert_eq!(detail.hash, "abc1234567890");
        assert_eq!(detail.author, "Test <test@example.com>");
        assert_eq!(detail.date, "Wed Dec 16 23:06:04 2026 +0800");
        assert_eq!(detail.message, "subject line\n\nbody line");
        assert!(detail.patch.starts_with("diff --git a/a.txt b/a.txt\n"));

        let empty =
            parse_commit_detail("commit abc\nAuthor: A\nAuthorDate: D\n\n    empty commit\n");
        assert_eq!(empty.message, "empty commit");
        assert!(empty.patch.is_empty());
    }

    #[test]
    fn commit_detail_returns_metadata_and_patch() {
        let Some((dir, repo)) = temp_repo("commit-detail") else {
            return;
        };
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.commit("change a\n\nmore detail").unwrap();
        let detail = repo.commit_detail("HEAD").unwrap();
        assert_eq!(detail.author, "Test <test@example.com>");
        assert!(!detail.date.is_empty());
        assert_eq!(detail.message, "change a\n\nmore detail");
        assert!(detail.patch.contains("diff --git a/a.txt b/a.txt"));
        assert!(detail.patch.contains("+two"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn commit_options_and_branch_management() {
        let Some((dir, repo)) = temp_repo("commit-options") else {
            return;
        };
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.commit_with(
            "signed commit",
            CommitOptions {
                sign_off: true,
                ..CommitOptions::default()
            },
        )
        .unwrap();
        let shown = repo.show("HEAD").unwrap();
        assert!(shown.contains("Signed-off-by: Test"));

        // Amend replaces the previous commit rather than adding a new one.
        std::fs::write(dir.join("a.txt"), "three\n").unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.commit_with(
            "amended",
            CommitOptions {
                amend: true,
                ..CommitOptions::default()
            },
        )
        .unwrap();
        let log = repo.log(5).unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].subject, "amended");

        let initial_branch = repo.status().unwrap().branch;
        repo.create_branch("feature").unwrap();
        assert_eq!(repo.status().unwrap().branch, "feature");
        let branches = repo.branches_detailed().unwrap();
        assert!(
            branches
                .iter()
                .any(|branch| branch.name == "feature" && branch.current)
        );
        repo.switch_branch(&initial_branch).unwrap();
        repo.delete_branch("feature", false).unwrap();
        assert!(
            repo.branches()
                .unwrap()
                .iter()
                .all(|name| name != "feature")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn status_lists_untracked_files_inside_directories() {
        let Some((dir, repo)) = temp_repo("nested-untracked") else {
            return;
        };
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();
        std::fs::write(dir.join("node_modules/.hunk"), "x").unwrap();

        let status = repo.status().unwrap();
        assert!(
            status
                .files
                .iter()
                .any(|file| file.path == "node_modules/.hunk")
        );
        assert!(!status.files.iter().any(|file| file.path.ends_with('/')));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn diff_and_discard() {
        let Some((dir, repo)) = temp_repo("discard") else {
            return;
        };
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        let diff = repo.diff("a.txt", false).unwrap();
        assert!(diff.text.contains("+two"));
        repo.discard(&["a.txt".to_string()]).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            "one\n"
        );
        std::fs::write(dir.join("new.txt"), "new").unwrap();
        repo.discard(&["new.txt".to_string()]).unwrap();
        assert!(!dir.join("new.txt").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stage_single_hunk() {
        let Some((dir, repo)) = temp_repo("hunks") else {
            return;
        };
        let original = (1..=20)
            .map(|line| format!("line {line}\n"))
            .collect::<String>();
        std::fs::write(dir.join("a.txt"), &original).unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.commit("base").unwrap();
        let changed = original
            .replace("line 2", "line two")
            .replace("line 18", "line eighteen");
        std::fs::write(dir.join("a.txt"), changed).unwrap();
        let hunks = repo.diff_hunks("a.txt", false).unwrap();
        assert_eq!(hunks.len(), 2);
        repo.stage_hunk(&hunks[0]).unwrap();
        let cached = repo.run(&["diff", "--cached"]).unwrap();
        assert!(cached.contains("+line two"));
        assert!(!cached.contains("+line eighteen"));
        // Unstaging uses a hunk parsed from the staged side, so the patch and
        // the side it applies to stay bound together.
        let staged = repo.diff_hunks("a.txt", true).unwrap();
        assert_eq!(staged.len(), 1);
        repo.stage_hunk(&staged[0]).unwrap();
        let cached = repo.run(&["diff", "--cached"]).unwrap();
        assert!(!cached.contains("+line two"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The inline diff action bar stages with `FileDiff::patch_for_hunk` plus
    /// `apply_index_hunk_patch`, and unstaging runs the same patch in reverse.
    #[test]
    fn a_file_diff_hunk_round_trips_through_the_index() {
        let Some((dir, repo)) = temp_repo("hunk-index") else {
            return;
        };
        let original = (1..=20)
            .map(|line| format!("line {line}\n"))
            .collect::<String>();
        std::fs::write(dir.join("a.txt"), &original).unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.commit("base").unwrap();
        let changed = original
            .replace("line 2", "line two")
            .replace("line 18", "line eighteen");
        std::fs::write(dir.join("a.txt"), changed.clone()).unwrap();

        let diff = FileDiff::build(
            "a.txt",
            "a.txt",
            false,
            Some(original.as_bytes()),
            Some(changed.as_bytes()),
            false,
        );
        assert_eq!(diff.hunks.len(), 2);
        let patch = diff.patch_for_hunk(0).unwrap();

        repo.apply_index_hunk_patch(&patch, false).unwrap();
        let cached = repo.run(&["diff", "--cached"]).unwrap();
        assert!(cached.contains("+line two"));
        assert!(!cached.contains("+line eighteen"));

        repo.apply_index_hunk_patch(&patch, true).unwrap();
        let cached = repo.run(&["diff", "--cached"]).unwrap();
        assert!(!cached.contains("+line two"));
        // The working tree still has the change; only the index moved.
        assert!(
            std::fs::read_to_string(dir.join("a.txt"))
                .unwrap()
                .contains("line two")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn branches_and_log() {
        let Some((dir, repo)) = temp_repo("log") else {
            return;
        };
        let branches = repo.branches().unwrap();
        assert!(!branches.is_empty());
        let log = repo.log(5).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].subject, "initial");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_unsafe_paths() {
        assert!(check_rel_bytes(b"../x").is_err());
        assert!(check_rel_bytes(b"-rf").is_err());
        assert!(check_rel_bytes(b"/etc/passwd").is_err());
        assert!(check_rel_bytes(b"src/main.rs").is_ok());
        #[cfg(windows)]
        {
            // Drive-absolute paths replace the root in `Path::join`, and a
            // colon also opens an NTFS alternate data stream.
            assert!(check_rel_bytes(b"C:/Windows/win.ini").is_err());
            assert!(check_rel_bytes(b"C:\\Windows\\win.ini").is_err());
            assert!(check_rel_bytes(b"file.txt:stream").is_err());
            // Backslash is a path separator only on Windows.
            assert!(check_rel_bytes(b"a\\..\\b").is_err());
        }
    }

    #[test]
    fn a_path_outside_the_worktree_is_refused() {
        let Some((dir, repo)) = temp_repo("escape") else {
            return;
        };
        let outside = dir
            .parent()
            .map(|parent| parent.join("cob-git-escape-outside.txt"))
            .unwrap();
        std::fs::write(&outside, "outside\n").unwrap();

        // A symlink inside the repository that points at a file outside it
        // must not be readable or writable through the hunk helpers.
        let link = dir.join("escape.txt");
        let linked = {
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_file(&outside, &link).is_ok()
            }
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&outside, &link).is_ok()
            }
        };
        if linked {
            assert!(matches!(
                repo.read_worktree(b"escape.txt"),
                Err(error) if error.message().contains("unsafe git path")
            ));
        }
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&outside);
    }

    fn numbered(lines: usize) -> String {
        (1..=lines).map(|line| format!("line {line}\n")).collect()
    }

    #[test]
    fn editing_working_text_updates_the_alignment() {
        let mut diff = FileDiff::build(
            "f.txt",
            "f.txt",
            false,
            Some(b"one\n"),
            Some(b"two\n"),
            false,
        );
        assert_eq!(diff.additions, 1);
        assert_eq!(diff.deletions, 1);
        diff.update_working_text("three\n");
        assert_eq!(diff.new_lines, vec!["three".to_string()]);
        assert_eq!(diff.additions, 1);
        assert_eq!(diff.deletions, 1);
        assert!(
            diff.rows
                .iter()
                .any(|row| row.new_text.as_deref() == Some("three"))
        );
        assert_eq!(diff.hunks.len(), 1);
    }

    #[test]
    fn editing_working_text_preserves_the_files_line_endings() {
        // The editor buffer is always LF; that must not downgrade a CRLF file
        // when the diff model is recomputed after an edit.
        let mut diff = FileDiff::build(
            "f.txt",
            "f.txt",
            false,
            Some(b"one\r\n"),
            Some(b"two\r\n"),
            false,
        );
        assert!(diff.new_crlf);
        diff.update_working_text("three\n");
        assert!(diff.new_crlf, "editing must not rewrite CRLF as LF");
        assert!(
            diff.worktree_matches(b"three\r\n"),
            "the stale diff must still match the CRLF file it was loaded from"
        );
        assert!(!diff.worktree_matches(b"three\n"));
    }

    #[test]
    fn worktree_matches_rejects_an_eol_or_bom_only_change() {
        let diff = FileDiff::build(
            "f.txt",
            "f.txt",
            false,
            Some(b"one\n"),
            Some(b"two\n"),
            false,
        );
        assert!(diff.worktree_matches(b"two\n"));
        assert!(!diff.worktree_matches(b"two\r\n"));
        assert!(!diff.worktree_matches(b"\xEF\xBB\xBFtwo\n"));
    }

    #[test]
    fn inserted_content_line_keeps_the_space_on_the_blank_line() {
        let diff = FileDiff::build(
            "f.txt",
            "f.txt",
            false,
            Some(b"A\n\nB\n"),
            Some(b"A\nnew line\n \nB\n"),
            false,
        );
        let added = diff.rows.iter().find(|row| {
            row.kind == DiffRowKind::Added && row.new_text.as_deref() == Some("new line")
        });
        assert!(
            added.is_some(),
            "the content line should be a plain addition"
        );
        let modified = diff.rows.iter().find(|row| {
            row.kind == DiffRowKind::Modified
                && row.old_text.as_deref() == Some("")
                && row.new_text.as_deref() == Some(" ")
        });
        assert!(
            modified.is_some(),
            "the old blank line should pair with the new space line"
        );
        assert!(
            !diff.rows.iter().any(|row| {
                row.kind == DiffRowKind::Modified && row.new_text.as_deref() == Some("new line")
            }),
            "the content line must not be paired with the old blank line"
        );
        assert_eq!(diff.hunks.len(), 1);
    }

    #[test]
    fn whitespace_only_line_edit_keeps_following_lines_aligned() {
        let old = "# cobdeck\n\n> desc\n\nimage\n\n## stack\n";
        let new = "# cobdeck\n \n> desc\n\nimage\n\n## stack\n";
        let diff = FileDiff::build(
            "README.md",
            "README.md",
            false,
            Some(old.as_bytes()),
            Some(new.as_bytes()),
            false,
        );
        assert_eq!(diff.hunks.len(), 1);
        let changed: Vec<_> = diff
            .rows
            .iter()
            .filter(|row| row.kind != DiffRowKind::Context)
            .collect();
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].kind, DiffRowKind::Modified);
        assert_eq!(changed[0].old_text.as_deref(), Some(""));
        assert_eq!(changed[0].new_text.as_deref(), Some(" "));
        assert_eq!(changed[0].old_line, Some(2));
        assert_eq!(changed[0].new_line, Some(2));
        // `> desc` and everything below it must stay context, not become a
        // false change caused by shifting lines to find a match.
        assert!(diff.rows.iter().any(|row| {
            row.kind == DiffRowKind::Context && row.old_text.as_deref() == Some("> desc")
        }));
        assert!(diff.rows.iter().all(|row| {
            row.kind == DiffRowKind::Context || row.old_text.as_deref() != Some("> desc")
        }));
    }

    #[test]
    fn side_by_side_diff_shows_two_aligned_hunks() {
        let Some((dir, repo)) = temp_repo("side-by-side") else {
            return;
        };
        let base = numbered(20);
        std::fs::write(dir.join("a.txt"), &base).unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.commit("base").unwrap();
        let changed = base
            .replace("line 2\n", "line two\n")
            .replace("line 18\n", "line eighteen\n");
        std::fs::write(dir.join("a.txt"), &changed).unwrap();

        let diff = repo.file_diff("a.txt", None, false).unwrap();
        assert!(!diff.binary);
        assert!(!diff.truncated);
        assert_eq!(diff.old_lines.len(), 20);
        assert_eq!(diff.new_lines.len(), 20);
        assert_eq!(diff.hunks.len(), 2);
        assert_eq!(diff.additions, 2);
        assert_eq!(diff.deletions, 2);
        let modified: Vec<_> = diff
            .rows
            .iter()
            .filter(|row| row.kind == DiffRowKind::Modified)
            .collect();
        assert_eq!(modified.len(), 2);
        assert_eq!(modified[0].old_text.as_deref(), Some("line 2"));
        assert_eq!(modified[0].new_text.as_deref(), Some("line two"));
        assert_eq!(modified[0].old_line, Some(2));
        assert_eq!(modified[0].new_line, Some(2));

        let first = &diff.hunks[0];
        assert_eq!(first.old_start, 0);
        assert_eq!(first.new_start, 0);
        assert_eq!(first.old_len, 5);
        assert_eq!(first.new_len, 5);
        let second = &diff.hunks[1];
        assert_eq!(second.old_start, 14);
        assert_eq!(second.new_start, 14);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn revert_one_worktree_hunk_keeps_the_others() {
        let Some((dir, repo)) = temp_repo("revert-hunk") else {
            return;
        };
        let base = numbered(20);
        std::fs::write(dir.join("a.txt"), &base).unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.commit("base").unwrap();
        let changed = base
            .replace("line 2\n", "line two\n")
            .replace("line 18\n", "line eighteen\n");
        std::fs::write(dir.join("a.txt"), &changed).unwrap();

        let diff = repo.file_diff("a.txt", None, false).unwrap();
        assert_eq!(diff.hunks.len(), 2);
        repo.revert_worktree_hunk(&diff, 0).unwrap();

        let after = std::fs::read_to_string(dir.join("a.txt")).unwrap();
        assert!(after.contains("line 2\n"));
        assert!(!after.contains("line two"));
        assert!(after.contains("line eighteen"));
        let status = repo.status().unwrap();
        let file = status
            .files
            .iter()
            .find(|file| file.path == "a.txt")
            .unwrap();
        assert!(file.unstaged);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn revert_one_index_hunk_keeps_the_other_staged() {
        let Some((dir, repo)) = temp_repo("revert-index-hunk") else {
            return;
        };
        let base = numbered(20);
        std::fs::write(dir.join("a.txt"), &base).unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.commit("base").unwrap();
        let changed = base
            .replace("line 2\n", "line two\n")
            .replace("line 18\n", "line eighteen\n");
        std::fs::write(dir.join("a.txt"), &changed).unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();

        let diff = repo.file_diff("a.txt", None, true).unwrap();
        assert_eq!(diff.hunks.len(), 2);
        assert!(diff.patch_for_hunk(0).unwrap().contains("+line two"));
        repo.revert_index_hunk(&diff, 0).unwrap();

        let cached = repo.run(&["diff", "--cached"]).unwrap();
        assert!(!cached.contains("+line two"));
        assert!(cached.contains("+line eighteen"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn applying_a_hunk_patch_undoes_a_revert() {
        let Some((dir, repo)) = temp_repo("apply-hunk-patch") else {
            return;
        };
        let base = numbered(10);
        std::fs::write(dir.join("a.txt"), &base).unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.commit("base").unwrap();
        let changed = base.replace("line 2\n", "line two\n");
        std::fs::write(dir.join("a.txt"), &changed).unwrap();

        // Working tree: revert, then apply the same hunk forward to undo it.
        let diff = repo.file_diff("a.txt", None, false).unwrap();
        let patch = diff.patch_for_hunk(0).unwrap();
        repo.revert_worktree_hunk(&diff, 0).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), base);
        repo.apply_worktree_patch(&patch).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), changed);

        // Index: same round trip against the staged side.
        repo.stage(&["a.txt".to_string()]).unwrap();
        let diff = repo.file_diff("a.txt", None, true).unwrap();
        let patch = diff.patch_for_hunk(0).unwrap();
        repo.revert_index_hunk(&diff, 0).unwrap();
        assert!(
            !repo
                .run(&["diff", "--cached"])
                .unwrap()
                .contains("+line two")
        );
        repo.apply_index_patch(&patch).unwrap();
        assert!(
            repo.run(&["diff", "--cached"])
                .unwrap()
                .contains("+line two")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stash_diff_shows_tracked_and_untracked_changes() {
        let Some((dir, repo)) = temp_repo("stash-diff") else {
            return;
        };
        std::fs::write(dir.join("a.txt"), "one\ntwo changed\n").unwrap();
        std::fs::write(dir.join("fresh.txt"), "fresh\n").unwrap();
        repo.stash("view me", true).unwrap();

        let stashes = repo.stash_list().unwrap();
        assert_eq!(stashes.len(), 1);
        assert!(stashes[0].name.contains("view me"));

        let diff = repo.stash_diff(&stashes[0].commit).unwrap();
        assert!(diff.contains("a.txt"));
        assert!(diff.contains("+two changed"));
        assert!(diff.contains("fresh.txt"));
        assert!(diff.contains("+fresh"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn revert_added_and_deleted_files_by_hunk() {
        let Some((dir, repo)) = temp_repo("revert-file-kinds") else {
            return;
        };
        // Staged new file: reverting its only hunk removes it from the index.
        std::fs::write(dir.join("new.txt"), "hello\nworld\n").unwrap();
        repo.stage(&["new.txt".to_string()]).unwrap();
        let added = repo.file_diff("new.txt", None, true).unwrap();
        assert!(!added.old_exists);
        assert_eq!(added.hunks.len(), 1);
        repo.revert_index_hunk(&added, 0).unwrap();
        assert!(repo.run(&["show", ":new.txt"]).is_err());
        let status = repo.status().unwrap();
        assert!(
            status
                .files
                .iter()
                .any(|file| file.path == "new.txt" && file.index == '?')
        );

        // Unstaged untracked file: reverting its only hunk deletes the file.
        let untracked = repo.file_diff("new.txt", None, false).unwrap();
        assert_eq!(untracked.hunks.len(), 1);
        repo.revert_worktree_hunk(&untracked, 0).unwrap();
        assert!(!dir.join("new.txt").exists());

        // Staged deletion: reverting the hunk restores the index entry.
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        let deleted = repo.file_diff("a.txt", None, true).unwrap();
        assert!(!deleted.new_exists);
        assert_eq!(deleted.hunks.len(), 1);
        repo.revert_index_hunk(&deleted, 0).unwrap();
        assert!(repo.run(&["show", ":a.txt"]).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn revert_index_hunk_with_uneven_line_counts() {
        let Some((dir, repo)) = temp_repo("uneven-index-hunk") else {
            return;
        };
        let base = "a\nb\nc\nd\ne\nf\ng\nh\n";
        std::fs::write(dir.join("a.txt"), base).unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.commit("base").unwrap();

        // Two old lines become three new lines.
        let more = "a\nb1\nb2\nb3\ne\nf\ng\nh\n";
        std::fs::write(dir.join("a.txt"), more).unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        let diff = repo.file_diff("a.txt", None, true).unwrap();
        assert_eq!(diff.hunks.len(), 1);
        repo.revert_index_hunk(&diff, 0).unwrap();
        assert_eq!(repo.run(&["show", ":a.txt"]).unwrap(), base);
        assert!(!repo.run(&["diff", "--cached"]).unwrap().contains("b1"));

        // Three old lines become one new line.
        let fewer = "a\nb1\ne\nf\ng\nh\n";
        std::fs::write(dir.join("a.txt"), fewer).unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        let diff = repo.file_diff("a.txt", None, true).unwrap();
        repo.revert_index_hunk(&diff, 0).unwrap();
        assert_eq!(repo.run(&["show", ":a.txt"]).unwrap(), base);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn discard_staged_rename_protects_new_source_file() {
        let (dir, repo) = temp_repo("discard-rename").unwrap();
        repo.run(&["mv", "a.txt", "b.txt"]).unwrap();
        let paths = ["b.txt".to_string(), "a.txt".to_string()];
        std::fs::write(dir.join("a.txt"), "independent").unwrap();
        let before = repo.run(&["status", "--porcelain"]).unwrap();
        assert!(repo.discard_staged(&paths).is_err());
        assert_eq!(repo.run(&["status", "--porcelain"]).unwrap(), before);
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "independent"
        );
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        repo.discard_staged(&paths).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");
        assert!(repo.status().unwrap().files.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn discard_staged_removes_index_and_worktree_changes() {
        let Some((dir, repo)) = temp_repo("discard-staged") else {
            return;
        };
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.discard_staged(&["a.txt".to_string()]).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");
        let status = repo.status().unwrap();
        assert!(status.files.iter().all(|file| file.path != "a.txt"));

        std::fs::write(dir.join("new.txt"), "new\n").unwrap();
        repo.stage(&["new.txt".to_string()]).unwrap();
        repo.discard_staged(&["new.txt".to_string()]).unwrap();
        assert!(!dir.join("new.txt").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn crlf_worktree_diff_and_revert_preserves_line_endings() {
        let Some((dir, repo)) = temp_repo("crlf") else {
            return;
        };
        let base = "one\r\ntwo\r\nthree\r\n";
        std::fs::write(dir.join("a.txt"), base).unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.commit("crlf").unwrap();
        let changed = "one\r\ntwo changed\r\nthree\r\n";
        std::fs::write(dir.join("a.txt"), changed).unwrap();

        let diff = repo.file_diff("a.txt", None, false).unwrap();
        assert!(!diff.binary);
        assert_eq!(diff.hunks.len(), 1);
        assert_eq!(diff.additions, 1);
        assert_eq!(diff.deletions, 1);
        assert_eq!(diff.rows[0].new_text.as_deref(), Some("one"));
        repo.revert_worktree_hunk(&diff, 0).unwrap();
        let bytes = std::fs::read(dir.join("a.txt")).unwrap();
        assert_eq!(bytes, base.as_bytes());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn refuses_stale_worktree_revert() {
        let Some((dir, repo)) = temp_repo("stale") else {
            return;
        };
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        let diff = repo.file_diff("a.txt", None, false).unwrap();
        std::fs::write(dir.join("a.txt"), "three\n").unwrap();
        assert!(repo.revert_worktree_hunk(&diff, 0).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "three\n"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn binary_files_are_marked_not_aligned() {
        let Some((dir, repo)) = temp_repo("binary") else {
            return;
        };
        std::fs::write(dir.join("a.bin"), [0u8, 1, 2, 3]).unwrap();
        repo.stage(&["a.bin".to_string()]).unwrap();
        let diff = repo.file_diff("a.bin", None, true).unwrap();
        assert!(diff.binary);
        assert!(diff.hunks.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parsed_hunks_are_bound_to_their_path_and_side() {
        let text = "@@ -1,3 +1,3 @@\n line one\n-line two\n+line two changed\n line three\n";
        let hunks = parse_hunks("dir/a.txt", true, text);
        assert_eq!(hunks.len(), 1);
        let hunk = &hunks[0];
        assert_eq!(hunk.path(), "dir/a.txt");
        assert!(hunk.staged());
        assert_eq!(hunk.old_start(), 1);
        assert_eq!(hunk.old_lines(), 3);

        // The patch always names the path the hunk was parsed for.
        let patch = hunk.patch();
        assert!(patch.starts_with("diff --git a/dir/a.txt b/dir/a.txt\n"));
        assert!(patch.contains("@@ -1,3 +1,3 @@"));
    }

    #[test]
    fn a_patch_keeps_the_missing_final_newline_markers() {
        let diff = FileDiff::build("a.txt", "a.txt", false, Some(b"one"), Some(b"two"), false);
        let patch = diff.patch_for_hunk(0).unwrap();
        assert!(
            patch.contains("-one\n\\ No newline at end of file\n"),
            "{patch}"
        );
        assert!(
            patch.contains("+two\n\\ No newline at end of file\n"),
            "{patch}"
        );
    }

    #[test]
    fn a_file_comparison_keeps_the_selected_left_and_right_order() {
        let diff = FileDiff::compare(
            "right.txt",
            "left.txt",
            Some(b"left\n"),
            Some(b"right\n"),
            false,
        );
        assert!(diff.is_comparison);
        assert_eq!(diff.old_path, "left.txt");
        assert_eq!(diff.path, "right.txt");
        assert_eq!(diff.old_lines, vec!["left"]);
        assert_eq!(diff.new_lines, vec!["right"]);
        assert_eq!(diff.hunks.len(), 1);
    }

    #[test]
    fn a_crlf_patch_keeps_carriage_returns() {
        let diff = FileDiff::build(
            "a.txt",
            "a.txt",
            false,
            Some(b"one\r\nold\r\n"),
            Some(b"one\r\nnew\r\n"),
            false,
        );
        let patch = diff.patch_for_hunk(0).unwrap();
        assert!(patch.contains(" one\r\n"), "{patch}");
        assert!(patch.contains("-old\r\n"), "{patch}");
        assert!(patch.contains("+new\r\n"), "{patch}");
    }

    #[test]
    fn patch_headers_quote_paths_git_would_misparse() {
        let diff = FileDiff::build(
            "a\"b.txt",
            "a\"b.txt",
            false,
            Some(b"one\n"),
            Some(b"two\n"),
            false,
        );
        let patch = diff.patch_for_hunk(0).unwrap();
        assert!(
            patch.starts_with("diff --git \"a/a\\\"b.txt\" \"b/a\\\"b.txt\"\n"),
            "{patch}"
        );
        assert!(patch.contains("--- \"a/a\\\"b.txt\"\n"), "{patch}");
    }

    #[test]
    fn a_stash_is_applied_by_commit_after_its_position_shifts() {
        let Some((dir, repo)) = temp_repo("stash-shift") else {
            return;
        };
        std::fs::write(dir.join("a.txt"), "one\nfirst\n").unwrap();
        repo.stash("first", false).unwrap();
        let first = repo.stash_list().unwrap()[0].commit.clone();
        std::fs::write(dir.join("a.txt"), "one\nsecond\n").unwrap();
        repo.stash("second", false).unwrap();

        // The first entry is now stash@{1}; applying its old position would
        // apply "second" instead.
        repo.stash_apply(&first, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "one\nfirst\n"
        );

        repo.stash_drop(&first).unwrap();
        let remaining = repo.stash_list().unwrap();
        assert_eq!(remaining.len(), 1);
        assert!(remaining[0].name.contains("second"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unstage_works_before_the_first_commit() {
        let Some((dir, repo)) = temp_repo_unborn("unstage-unborn") else {
            return;
        };
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.unstage(&["a.txt".to_string()]).unwrap();
        let status = repo.status().unwrap();
        assert!(
            status
                .files
                .iter()
                .any(|file| file.path == "a.txt" && file.unstaged && !file.staged),
            "the file should be untracked again"
        );
        assert!(dir.join("a.txt").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn discard_staged_works_before_the_first_commit() {
        let Some((dir, repo)) = temp_repo_unborn("discard-unborn") else {
            return;
        };
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.discard_staged(&["a.txt".to_string()]).unwrap();
        assert!(!dir.join("a.txt").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn git_editor_is_pinned_so_a_command_never_opens_one() {
        let Some((dir, repo)) = temp_repo("editor-env") else {
            return;
        };
        let editor = repo.run(&["var", "GIT_EDITOR"]).unwrap();
        assert_eq!(editor.trim(), "true");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_hung_command_is_killed_at_its_deadline() {
        let mut command = if cfg!(windows) {
            let mut command = Command::new("ping");
            command.args(["-n", "30", "127.0.0.1"]);
            command
        } else {
            let mut command = Command::new("sleep");
            command.arg("30");
            command
        };
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command.spawn().unwrap();
        let started = Instant::now();
        let result = wait_with_timeout(child, None, Duration::from_millis(200));
        assert!(result.is_err());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_subdirectory_workspace_keeps_paths_relative_to_the_workspace() {
        let dir = std::env::temp_dir().join(format!(
            "cob-git-subdir-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("crates/pkg")).unwrap();
        let run = |args: &[&str]| {
            git_command()
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .ok()
                .filter(|output| output.status.success())
        };
        run(&["init"])
            .or_else(|| run(&["init", "-b", "main"]))
            .unwrap();
        run(&["config", "user.email", "test@example.com"]).unwrap();
        run(&["config", "user.name", "Test"]).unwrap();
        run(&["config", "core.autocrlf", "false"]).unwrap();
        // The setting that used to make status report repository-root paths.
        run(&["config", "status.relativePaths", "false"]).unwrap();
        std::fs::write(dir.join("crates/pkg/a.txt"), "one\n").unwrap();
        std::fs::write(dir.join("root.txt"), "root\n").unwrap();
        run(&["add", "-A"]).unwrap();
        run(&["commit", "-m", "initial"]).unwrap();
        std::fs::write(dir.join("crates/pkg/a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("root.txt"), "root changed\n").unwrap();

        let repo = GitRepo::new(dir.join("crates/pkg")).unwrap();
        let status = repo.status().unwrap();
        let paths: Vec<&str> = status.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, vec!["a.txt"]);
        let diff = repo.file_diff("a.txt", None, false).unwrap();
        assert_eq!(diff.new_lines, vec!["one".to_string(), "two".to_string()]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_in_progress_revert_is_detected() {
        let Some((dir, repo)) = temp_repo("revert-head") else {
            return;
        };
        std::fs::write(dir.join(".git/REVERT_HEAD"), "0".repeat(40)).unwrap();
        assert_eq!(repo.operation(), GitOperation::Revert);
        assert_eq!(repo.operation().label(), "revert");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_in_progress_merge_and_cherry_pick_are_detected() {
        let Some((dir, repo)) = temp_repo("merge-head") else {
            return;
        };
        std::fs::write(dir.join(".git/MERGE_HEAD"), "0".repeat(40)).unwrap();
        assert_eq!(repo.operation(), GitOperation::Merge);
        assert_eq!(repo.operation().label(), "merge");
        // `status` carries the operation into the SCM view model, not just the
        // standalone probe.
        assert_eq!(repo.status().unwrap().operation, GitOperation::Merge);

        std::fs::remove_file(dir.join(".git/MERGE_HEAD")).unwrap();
        std::fs::write(dir.join(".git/CHERRY_PICK_HEAD"), "0".repeat(40)).unwrap();
        assert_eq!(repo.operation(), GitOperation::CherryPick);
        assert_eq!(repo.operation().label(), "cherry-pick");
        assert!(repo.operation().is_active());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_in_progress_rebase_is_detected_in_both_backends() {
        let Some((dir, repo)) = temp_repo("rebase-head") else {
            return;
        };
        // The merge backend (interactive rebase, the modern default).
        std::fs::create_dir_all(dir.join(".git/rebase-merge")).unwrap();
        assert_eq!(repo.operation(), GitOperation::Rebase);
        assert_eq!(repo.operation().label(), "rebase");
        assert_eq!(repo.status().unwrap().operation, GitOperation::Rebase);

        // The apply backend (`git rebase --apply`, `git am`).
        std::fs::remove_dir_all(dir.join(".git/rebase-merge")).unwrap();
        std::fs::create_dir_all(dir.join(".git/rebase-apply")).unwrap();
        assert_eq!(repo.operation(), GitOperation::Rebase);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_conflicted_merge_reports_the_merge_operation() {
        let Some((dir, repo)) = temp_repo("merge-conflict") else {
            return;
        };
        let run = |args: &[&str]| {
            git_command()
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .map(|output| output.status.success())
                .unwrap_or(false)
        };
        let branch = git_command()
            .arg("-C")
            .arg(&dir)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .unwrap_or_default();
        assert!(!branch.is_empty(), "cannot read the initial branch name");
        assert!(run(&["branch", "side"]));
        std::fs::write(dir.join("a.txt"), "from the main branch\n").unwrap();
        assert!(run(&["commit", "-am", "main edit"]));
        assert!(run(&["checkout", "side"]));
        std::fs::write(dir.join("a.txt"), "from the side branch\n").unwrap();
        assert!(run(&["commit", "-am", "side edit"]));

        // A real conflicting merge leaves MERGE_HEAD behind, exactly as the
        // SCM "Continue" action expects to find it.
        assert!(!run(&["merge", &branch]), "the merge must conflict");
        assert_eq!(repo.operation(), GitOperation::Merge);
        let status = repo.status().unwrap();
        assert_eq!(status.operation, GitOperation::Merge);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reverting_a_stale_index_hunk_is_refused() {
        let Some((dir, repo)) = temp_repo("stale-index") else {
            return;
        };
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        let diff = repo.file_diff("a.txt", None, true).unwrap();
        // Stage a second edit after the diff was loaded.
        std::fs::write(dir.join("a.txt"), "one\nthree\n").unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        let error = repo.revert_index_hunk(&diff, 0).unwrap_err();
        assert!(
            error.message().contains("staged content changed"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn diff_hunk_operations_require_an_existing_hunk() {
        let diff = FileDiff::build(
            "a.txt",
            "a.txt",
            false,
            Some(b"one\n"),
            Some(b"two\n"),
            false,
        );
        assert!(diff.reverted_worktree_bytes(9).is_err());
        assert!(diff.patch_for_hunk(9).is_err());
    }

    #[test]
    fn branches_carry_ahead_and_behind_from_the_track_string() {
        let branches = parse_branches_detailed(
            "main\torigin/main\t[ahead 1, behind 2]\t*\n\
             feature\torigin/feature\t\t\n\
             local\t\t[gone]\t\n\
             tracking\torigin/tracking\t[ahead 5]\t\n\
             behind\torigin/behind\t[behind 3]\t",
        );
        assert_eq!(branches.len(), 5);

        assert_eq!(branches[0].name, "main");
        assert!(branches[0].current);
        assert_eq!(branches[0].upstream.as_deref(), Some("origin/main"));
        assert_eq!((branches[0].ahead, branches[0].behind), (1, 2));

        assert!(!branches[1].current);
        assert_eq!(branches[1].upstream.as_deref(), Some("origin/feature"));
        assert_eq!((branches[1].ahead, branches[1].behind), (0, 0));

        // A gone upstream stays a branch but is neither ahead nor behind.
        assert_eq!(branches[2].upstream, None);
        assert_eq!((branches[2].ahead, branches[2].behind), (0, 0));

        assert_eq!((branches[3].ahead, branches[3].behind), (5, 0));
        assert_eq!((branches[4].ahead, branches[4].behind), (0, 3));

        // A malformed count must not panic or leak into the other side.
        assert_eq!(parse_track("[ahead two, behind 4]"), (0, 4));
        assert_eq!(parse_track(""), (0, 0));
    }

    #[test]
    fn a_hunk_patch_handles_crlf_and_a_missing_final_newline() {
        let Some((dir, repo)) = temp_repo("patch-line-endings") else {
            return;
        };
        // The committed side and the edited side both end without a newline
        // and use CRLF, the combination `git apply` is strict about.
        std::fs::write(dir.join("a.txt"), b"one\r\ntwo").unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();
        repo.commit("base").unwrap();
        std::fs::write(dir.join("a.txt"), b"one\r\nTWO").unwrap();
        repo.stage(&["a.txt".to_string()]).unwrap();

        let diff = repo.file_diff("a.txt", None, true).unwrap();
        let patch = diff.patch_for_hunk(0).unwrap();
        assert!(patch.contains("\\ No newline at end of file"), "{patch}");
        // A terminated line keeps its CRLF; the unterminated last line carries
        // no CR at all, because the CR is part of the newline it lacks.
        assert!(patch.contains(" one\r\n"), "context lost CRLF: {patch}");
        assert!(
            patch.contains("+TWO\n"),
            "the last line gained a CR: {patch}"
        );

        // Reverting the staged hunk runs `git apply --cached --reverse`; the
        // marker and the CRLF endings must satisfy it.
        repo.revert_index_hunk(&diff, 0).unwrap();
        assert_eq!(repo.run(&["show", ":a.txt"]).unwrap(), "one\r\ntwo");

        // Applying the same patch forward restores the staged change.
        repo.apply_index_patch(&patch).unwrap();
        assert!(repo.run(&["show", ":a.txt"]).unwrap().contains("TWO"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unknown_revision_is_classified_from_the_failure() {
        let Some((dir, repo)) = temp_repo("unknown-revision") else {
            return;
        };
        let error = repo.show("deadbeef").unwrap_err();
        assert_eq!(error.kind(), GitErrorKind::UnknownRevision, "{error}");
        assert_eq!(error.to_string(), error.message());

        // A path absent from a known tree stays a missing side, not an
        // unknown revision.
        assert!(matches!(
            repo.read_blob(None, b"missing.txt"),
            Ok(RawSide::Missing)
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_permission_denied_blob_read_is_not_reported_as_missing() {
        use std::os::unix::fs::PermissionsExt;
        let Some((dir, repo)) = temp_repo("permission") else {
            return;
        };
        let path = dir.join("secret.txt");
        std::fs::write(&path, b"secret\n").unwrap();
        repo.stage(&["secret.txt".to_string()]).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o000);
        std::fs::set_permissions(&path, permissions).unwrap();

        // Root can read anything; the permission failure cannot be produced.
        if std::fs::File::open(&path).is_ok() {
            let _ = std::fs::remove_dir_all(dir);
            return;
        }

        let error = repo.read_worktree(b"secret.txt").unwrap_err();
        assert_eq!(error.kind(), GitErrorKind::PermissionDenied, "{error}");
        // A permission failure must surface through the diff path instead of
        // turning into "the file is absent".
        let error = repo.file_diff("secret.txt", None, false).unwrap_err();
        assert_eq!(error.kind(), GitErrorKind::PermissionDenied, "{error}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_new_executable_file_gets_its_real_mode() {
        let Some((dir, repo)) = temp_repo("exec-mode") else {
            return;
        };
        std::fs::write(dir.join("tool.sh"), b"#!/bin/sh\necho hi\n").unwrap();
        // `update-index --chmod=+x` sets the index bit explicitly, so this
        // works on Windows too (core.filemode is not involved).
        assert!(repo.run(&["add", "tool.sh"]).is_ok());
        assert!(repo.run(&["update-index", "--chmod=+x", "tool.sh"]).is_ok());

        let diff = repo.file_diff("tool.sh", None, true).unwrap();
        assert!(!diff.old_exists);
        assert_eq!(diff.new_mode, Some(0o100755));
        let patch = diff.patch_for_hunk(0).unwrap();
        assert!(patch.contains("new file mode 100755"), "{patch}");

        // `git apply` accepts the emitted header and removes the new entry.
        repo.revert_index_hunk(&diff, 0).unwrap();
        assert!(repo.run(&["diff", "--cached", "--quiet"]).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_mode_change_is_carried_into_the_patch() {
        let Some((dir, repo)) = temp_repo("mode-change") else {
            return;
        };
        std::fs::write(dir.join("tool.sh"), b"one\n").unwrap();
        assert!(repo.run(&["add", "tool.sh"]).is_ok());
        assert!(repo.run(&["update-index", "--chmod=+x", "tool.sh"]).is_ok());
        repo.commit("executable").unwrap();

        std::fs::write(dir.join("tool.sh"), b"two\n").unwrap();
        assert!(repo.run(&["add", "tool.sh"]).is_ok());
        assert!(repo.run(&["update-index", "--chmod=-x", "tool.sh"]).is_ok());

        let diff = repo.file_diff("tool.sh", None, true).unwrap();
        assert_eq!(diff.old_mode, Some(0o100755));
        assert_eq!(diff.new_mode, Some(0o100644));
        let patch = diff.patch_for_hunk(0).unwrap();
        assert!(
            patch.contains("old mode 100755\nnew mode 100644"),
            "{patch}"
        );

        // Reverse-applying must undo both the content and the mode change.
        repo.revert_index_hunk(&diff, 0).unwrap();
        assert!(repo.run(&["diff", "--cached", "--quiet"]).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_path_is_staged_and_read_back_exactly() {
        use std::os::unix::ffi::OsStrExt;
        let Some((dir, repo)) = temp_repo("raw-path") else {
            return;
        };
        let name: &[u8] = b"bad-\xff-name";
        let path = dir.join(std::ffi::OsStr::from_bytes(name));
        std::fs::write(&path, b"hello\n").unwrap();

        let status = repo.status().unwrap();
        let file = status
            .files
            .iter()
            .find(|file| file.path_bytes().as_slice() == name)
            .unwrap_or_else(|| {
                panic!(
                    "status lost the raw path; saw {:?}",
                    status
                        .files
                        .iter()
                        .map(|file| &file.path)
                        .collect::<Vec<_>>()
                )
            });
        assert!(!file.path.contains('\u{fffd}'));

        // The public String API decodes the escaped form back to the exact
        // bytes, so staging works without an app-layer change.
        repo.stage(std::slice::from_ref(&file.path)).unwrap();
        let status = repo.status().unwrap();
        let staged = status
            .files
            .iter()
            .find(|file| file.path_bytes().as_slice() == name)
            .expect("the staged entry must keep its raw path");
        assert!(staged.staged);

        // Reading the index side of the diff also uses the exact bytes.
        let diff = repo.file_diff(&file.path, None, true).unwrap();
        assert!(!diff.binary);
        assert_eq!(diff.new_lines, vec!["hello".to_string()]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
