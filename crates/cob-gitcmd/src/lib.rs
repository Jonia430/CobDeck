//! Git command construction and path/revision validation shared by the local
//! argv runner (`cob-git`) and the remote `git -C` shell commands (`scm.rs`).
//!
//! A [`GitCommand`] keeps its arguments as literals (subcommands and flags,
//! emitted verbatim) and data (roots, paths, revisions, messages, quoted for
//! the shell). The same value renders either as an argv list for
//! `Command::arg` or as a POSIX shell string through a caller-supplied quoting
//! function, so the two backends cannot drift.
//!
//! Validation happens while the command is built: a path that could escape the
//! work tree, start with `-` or carry an NTFS stream, and a revision/branch
//! that could be parsed as an option, are rejected before any process runs.

use std::fmt;

/// Which path rules a command must follow. A remote workspace is always POSIX,
/// even when the app runs on Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathPlatform {
    Windows,
    Posix,
}

impl PathPlatform {
    /// Rules for the machine running the local backend.
    pub const fn host() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Posix
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitCommandError {
    InvalidPath(String),
    /// A path supplied as raw bytes (a repository path that is not valid
    /// UTF-8) was refused. The bytes are kept so an error message can show
    /// them without pretending they were valid text.
    InvalidPathBytes(Vec<u8>),
    InvalidRevision(String),
    InvalidBranch(String),
}

impl fmt::Display for GitCommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(path) => write!(formatter, "unsafe git path: {path}"),
            Self::InvalidPathBytes(path) => write!(
                formatter,
                "unsafe git path: {}",
                String::from_utf8_lossy(path)
            ),
            Self::InvalidRevision(revision) => write!(formatter, "invalid revision: {revision}"),
            Self::InvalidBranch(branch) => write!(formatter, "invalid branch name: {branch}"),
        }
    }
}

impl std::error::Error for GitCommandError {}

/// Reject a workspace-relative path before it reaches Git.
///
/// Both platforms reject an empty path, a leading `-` (an option in disguise),
/// a leading `/`, a NUL and any `..` component. Windows additionally rejects a
/// leading `\` and any `:` (drive-absolute paths and NTFS alternate data
/// streams); POSIX keeps `:` and `\` because they are legal file name bytes.
pub fn check_path(path: &str, platform: PathPlatform) -> Result<(), GitCommandError> {
    check_path_bytes(path.as_bytes(), platform)
        .map_err(|_| GitCommandError::InvalidPath(path.to_string()))
}

/// Byte form of [`check_path`]. Git reports repository paths as raw bytes, so
/// a path that is not valid UTF-8 (legal on POSIX) is validated here without
/// ever decoding it. Bytes at or above `0x80` are ordinary file-name bytes;
/// only control characters are refused (Unicode controls when the bytes are
/// valid UTF-8, ASCII controls otherwise).
pub fn check_path_bytes(path: &[u8], platform: PathPlatform) -> Result<(), GitCommandError> {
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
        // A newline or other control character cannot be represented safely
        // in a patch header; refuse it instead of letting it inject structure.
        || has_control
        || match platform {
            PathPlatform::Windows => {
                path.starts_with(b"\\") || path.contains(&b':') || has_parent(b"/\\")
            }
            PathPlatform::Posix => has_parent(b"/"),
        };
    if unsafe_path {
        return Err(GitCommandError::InvalidPathBytes(path.to_vec()));
    }
    Ok(())
}

/// Validate a revision expression (`HEAD`, `HEAD~1`, `main`, ...). `~` and `^`
/// stay allowed because they are normal revision syntax.
pub fn check_revision(revision: &str) -> Result<(), GitCommandError> {
    let invalid = revision.is_empty()
        || revision.starts_with('-')
        || revision.contains("..")
        || revision.contains("@{")
        || revision.chars().any(|ch| {
            ch.is_control() || ch.is_whitespace() || matches!(ch, ':' | '\\' | '*' | '?' | '[')
        });
    if invalid {
        return Err(GitCommandError::InvalidRevision(revision.to_string()));
    }
    Ok(())
}

/// Validate a branch name with the same rules `git check-ref-format` applies.
pub fn check_branch(branch: &str) -> Result<(), GitCommandError> {
    let invalid = branch.is_empty()
        || branch == "@"
        || branch.starts_with('-')
        || branch.starts_with('.')
        || branch.starts_with('/')
        || branch.ends_with('.')
        || branch.ends_with('/')
        || branch.ends_with(".lock")
        || branch.contains("..")
        || branch.contains("@{")
        || branch.contains("//")
        || branch
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || " ~^:?*[\\".contains(ch));
    if invalid {
        return Err(GitCommandError::InvalidBranch(branch.to_string()));
    }
    Ok(())
}

/// Literals are emitted verbatim; data is quoted for the shell and passed as
/// one argument for argv.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Literal(&'static str),
    Data(String),
    /// Raw path bytes. The local argv backend receives them unchanged so a
    /// repository path that is not valid UTF-8 stays operable. The shell
    /// form cannot carry arbitrary bytes (SSH commands are text), so it
    /// falls back to a lossy string; remote workspaces must report that gap.
    RawData(Vec<u8>),
}

/// One `git -C <root> ...` invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitCommand {
    root: String,
    parts: Vec<Part>,
}

impl GitCommand {
    pub fn new(root: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            parts: Vec::new(),
        }
    }

    /// A subcommand or flag. The caller is responsible for it being a
    /// constant, never user input.
    pub fn literal(mut self, value: &'static str) -> Self {
        self.parts.push(Part::Literal(value));
        self
    }

    /// A value that came from the user, the repository or the filesystem.
    pub fn data(mut self, value: impl Into<String>) -> Self {
        self.parts.push(Part::Data(value.into()));
        self
    }

    /// A path that arrived as raw repository bytes.
    pub fn raw_data(mut self, value: impl Into<Vec<u8>>) -> Self {
        self.parts.push(Part::RawData(value.into()));
        self
    }

    /// Arguments after `git -C <root>`, for the local argv backend.
    pub fn args(&self) -> Vec<String> {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Literal(value) => (*value).to_string(),
                Part::Data(value) => value.clone(),
                Part::RawData(value) => String::from_utf8_lossy(value).into_owned(),
            })
            .collect()
    }

    /// Arguments as the exact bytes the operating system must receive. Use
    /// this with the local argv backend so non-UTF-8 paths are preserved.
    pub fn args_bytes(&self) -> Vec<Vec<u8>> {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Literal(value) => value.as_bytes().to_vec(),
                Part::Data(value) => value.as_bytes().to_vec(),
                Part::RawData(value) => value.clone(),
            })
            .collect()
    }

    /// POSIX shell form. `quote` is the app's single quoting rule
    /// (`cob_session::posix_quote`). Raw bytes are rendered lossily because a
    /// shell command is text; see [`Part::RawData`].
    pub fn shell(&self, quote: impl Fn(&str) -> String) -> String {
        let mut out = format!("git -C {}", quote(&self.root));
        for part in &self.parts {
            out.push(' ');
            match part {
                Part::Literal(value) => out.push_str(value),
                Part::Data(value) => out.push_str(&quote(value)),
                Part::RawData(value) => out.push_str(&quote(&String::from_utf8_lossy(value))),
            }
        }
        out
    }
}

/// Join commands with `&&`, as the remote runner expects one shell string.
pub fn shell_and(commands: &[GitCommand], quote: impl Fn(&str) -> String) -> String {
    commands
        .iter()
        .map(|command| command.shell(&quote))
        .collect::<Vec<_>>()
        .join(" && ")
}

/// Environment pinned on the remote shell for read-only Git commands.
///
/// The SSH exec channel has no local caller environment, so these assignments
/// are the only place the same guarantees as the local backend's pinned
/// environment are made: no pager, no credential prompt, no editor, literal
/// pathspecs, a C locale for stable error text, and `GIT_OPTIONAL_LOCKS=0` so
/// reading status or a diff never rewrites or waits on a huge index.
pub const REMOTE_READ_ENV: &str = "LANG=C LC_ALL=C GIT_PAGER=cat GIT_TERMINAL_PROMPT=0 GIT_ASKPASS= GIT_NO_LAZY_FETCH=1 GIT_OPTIONAL_LOCKS=0 GIT_LITERAL_PATHSPECS=1 GIT_EDITOR=true GIT_MERGE_AUTOEDIT=no";

/// Environment pinned on the remote shell for Git commands that may write.
///
/// A command that wants a prompt or editor must fail instead of blocking on a
/// non-interactive SSH channel.
pub const REMOTE_WRITE_ENV: &str = "LANG=C LC_ALL=C GIT_PAGER=cat GIT_TERMINAL_PROMPT=0 GIT_ASKPASS= GIT_OPTIONAL_LOCKS=0 GIT_LITERAL_PATHSPECS=1 GIT_EDITOR=true GIT_MERGE_AUTOEDIT=no";

/// Render one remote command with pinned environment assignments.
pub fn env_shell(command: &GitCommand, env: &str, quote: impl Fn(&str) -> String) -> String {
    format!("env {env} {}", command.shell(quote))
}

/// Render chained remote commands with the environment applied to each one.
/// A bare `env ... cmd1 && cmd2` prefix only reaches `cmd1`.
pub fn env_shell_and(commands: &[GitCommand], env: &str, quote: impl Fn(&str) -> String) -> String {
    commands
        .iter()
        .map(|command| env_shell(command, env, &quote))
        .collect::<Vec<_>>()
        .join(" && ")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommitFlags {
    pub amend: bool,
    pub all: bool,
    pub sign_off: bool,
    pub no_verify: bool,
    pub allow_empty: bool,
}

impl CommitFlags {
    /// Flags shared by the local and remote renderings.
    fn push(&self, command: GitCommand) -> GitCommand {
        let mut command = command;
        if self.amend {
            command = command.literal("--amend");
        }
        if self.all {
            command = command.literal("--all");
        }
        if self.sign_off {
            command = command.literal("--signoff");
        }
        if self.no_verify {
            command = command.literal("--no-verify");
        }
        if self.allow_empty {
            command = command.literal("--allow-empty");
        }
        command
    }

    /// The remote form, which carries the message on the command line.
    pub fn message(self, root: &str, message: &str) -> GitCommand {
        if message.is_empty() {
            return self
                .push(GitCommand::new(root).literal("commit"))
                .literal("--no-edit");
        }
        self.push(GitCommand::new(root).literal("commit"))
            .literal("-m")
            .data(message)
    }

    /// The local form: `--quiet` keeps the progress output off the UI thread,
    /// and the message goes over stdin so it can contain anything.
    pub fn file_stdin(self, root: &str) -> GitCommand {
        self.push(GitCommand::new(root).literal("commit").literal("--quiet"))
            .literal("--file")
            .literal("-")
    }

    pub fn no_edit(self, root: &str) -> GitCommand {
        self.push(GitCommand::new(root).literal("commit"))
            .literal("--no-edit")
    }
}

pub fn status(root: &str) -> GitCommand {
    // Pin the path base: the UI, `diff -- <path>` and `root.join(path)` all
    // assume paths relative to the workspace root. A user config with
    // `status.relativePaths=false` would otherwise report repository-root
    // paths, which `diff` cannot match from a subdirectory workspace.
    //
    // The text form is what the SSH backend can carry; the local backend uses
    // [`status_raw`] so path bytes are never decoded lossily.
    GitCommand::new(root)
        .literal("-c")
        .literal("status.relativePaths=true")
        .literal("status")
        .literal("--porcelain=v2")
        .literal("--branch")
        .literal("--untracked-files=all")
        .literal("--ignored=matching")
}

/// Local `git status` whose paths are NUL-terminated raw bytes.
///
/// With `-z`, porcelain v2 reports paths relative to the repository root
/// regardless of `status.relativePaths`. The caller strips the workspace
/// prefix (from `git rev-parse --show-prefix`) before building its model.
pub fn status_raw(root: &str) -> GitCommand {
    GitCommand::new(root)
        .literal("status")
        .literal("--porcelain=v2")
        .literal("-z")
        .literal("--branch")
        .literal("--untracked-files=all")
        .literal("--ignored=matching")
}

pub fn branch_list(root: &str) -> GitCommand {
    GitCommand::new(root)
        .literal("branch")
        .literal("--format=%(refname:short)")
}

pub fn log(root: &str, limit: usize) -> GitCommand {
    GitCommand::new(root)
        .literal("log")
        .literal("-n")
        .data(limit.to_string())
        .literal("--format=%h%x09%an%x09%ad%x09%s")
        .literal("--date=short")
}

pub fn diff(
    root: &str,
    path: &str,
    staged: bool,
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path(path, platform)?;
    let mut command = GitCommand::new(root)
        .literal("diff")
        .literal("--no-color")
        .literal("--no-ext-diff")
        .literal("--unified=3")
        .literal("--relative");
    if staged {
        command = command.literal("--cached");
    }
    Ok(command.literal("--").data(path))
}

/// One workspace-relative file's unified patch. Renames pass both endpoints to
/// the same `git diff`, so Git compares the original and destination objects in
/// one invocation instead of producing an unrelated delete and add.
pub fn diff_paths(
    root: &str,
    path: &str,
    orig_path: Option<&str>,
    staged: bool,
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path(path, platform)?;
    let orig_path = orig_path.filter(|orig| *orig != path);
    if let Some(orig_path) = orig_path {
        check_path(orig_path, platform)?;
    }
    let mut command = GitCommand::new(root)
        .literal("diff")
        .literal("--no-color")
        .literal("--no-ext-diff")
        .literal("--no-textconv")
        .literal("--find-renames")
        .literal("--unified=3")
        .literal("--relative");
    if staged {
        command = command.literal("--cached");
    }
    command = command.literal("--").data(path);
    if let Some(orig_path) = orig_path {
        command = command.data(orig_path);
    }
    Ok(command)
}

/// Byte form of [`diff`] for a repository path that may not be valid UTF-8.
pub fn diff_bytes(
    root: &str,
    path: &[u8],
    staged: bool,
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path_bytes(path, platform)?;
    let mut command = GitCommand::new(root)
        .literal("diff")
        .literal("--no-color")
        .literal("--no-ext-diff")
        .literal("--unified=3")
        .literal("--relative");
    if staged {
        command = command.literal("--cached");
    }
    Ok(command.literal("--").raw_data(path.to_vec()))
}

/// Check whether a path is in Git's index. `--error-unmatch` exits 1 for an
/// untracked path, which gives the remote backend a locale-independent test.
pub fn ls_files(
    root: &str,
    path: &str,
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path(path, platform)?;
    Ok(GitCommand::new(root)
        .literal("ls-files")
        .literal("--error-unmatch")
        .literal("--")
        .data(path))
}

/// `git diff --raw -z` for one path. The caller reads the two file modes from
/// the machine-readable record instead of guessing them.
pub fn diff_raw_bytes(
    root: &str,
    path: &[u8],
    staged: bool,
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path_bytes(path, platform)?;
    let mut command = GitCommand::new(root)
        .literal("diff")
        .literal("--raw")
        .literal("-z")
        .literal("--no-color")
        .literal("--no-ext-diff")
        .literal("--relative");
    if staged {
        command = command.literal("--cached");
    }
    Ok(command.literal("--").raw_data(path.to_vec()))
}

/// A one-hunk patch for `git apply`, used by both the local hunk buttons and
/// the remote SSH path. `header` and `body` come from `git diff` itself, so
/// only the path needs validation (done by the caller before this point).
pub fn hunk_patch(path: &str, header: &str, body: &str) -> String {
    format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n{header}\n{body}")
}

/// `git apply` reading a patch from stdin.
pub fn apply(root: &str, cached: bool, reverse: bool) -> GitCommand {
    let mut command = GitCommand::new(root).literal("apply");
    if cached {
        command = command.literal("--cached");
    }
    command = command.literal("--whitespace=nowarn");
    if reverse {
        command = command.literal("--reverse");
    }
    command.literal("-")
}

/// `git show <revision:path>` or, with no revision, the index copy `:<path>`.
pub fn show_file(
    root: &str,
    revision: Option<&str>,
    path: &str,
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path(path, platform)?;
    // `./` makes the path relative to the current directory (the workspace
    // root) instead of the repository root. Without it, a workspace that is a
    // subdirectory of the repository cannot read its own index or HEAD blobs.
    let spec = match revision {
        Some(revision) => {
            check_revision(revision)?;
            format!("{revision}:./{path}")
        }
        None => format!(":./{path}"),
    };
    Ok(GitCommand::new(root).literal("show").data(spec))
}

/// Byte form of [`show_file`]. The revision/path spec is assembled as bytes so
/// a non-UTF-8 repository path reaches `git show` unchanged.
pub fn show_file_bytes(
    root: &str,
    revision: Option<&str>,
    path: &[u8],
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path_bytes(path, platform)?;
    let mut spec = Vec::with_capacity(path.len() + 16);
    match revision {
        Some(revision) => {
            check_revision(revision)?;
            spec.extend_from_slice(revision.as_bytes());
            spec.push(b':');
        }
        None => spec.push(b':'),
    }
    spec.extend_from_slice(b"./");
    spec.extend_from_slice(path);
    Ok(GitCommand::new(root).literal("show").raw_data(spec))
}

/// Full commit view: metadata and patch for one revision.
///
/// `-m --first-parent` makes a merge commit show one unified patch against
/// its first parent instead of Git's combined diff, so every commit's patch
/// has the same file structure the diff viewer parses.
pub fn show_commit(root: &str, revision: &str) -> Result<GitCommand, GitCommandError> {
    check_revision(revision)?;
    Ok(GitCommand::new(root)
        .literal("show")
        .literal("-m")
        .literal("--first-parent")
        .literal("--no-color")
        .literal("--no-ext-diff")
        .literal("--format=fuller")
        .literal("--patch")
        .data(revision))
}

/// One stash entry as a patch. The reference is built here, so the caller never
/// needs to spell `stash@{n}` (which revision validation rejects).
/// `git stash show` for one stash commit. The commit id is used instead of a
/// positional `stash@{n}`: positions shift when another stash is added or
/// dropped between listing and clicking.
pub fn stash_show(root: &str, commit: &str, include_untracked: bool) -> GitCommand {
    let mut command = GitCommand::new(root).literal("stash").literal("show");
    if include_untracked {
        command = command.literal("--include-untracked");
    }
    command
        .literal("--patch")
        .literal("--no-color")
        .data(commit)
}

pub fn stage_all(root: &str) -> GitCommand {
    GitCommand::new(root).literal("add").literal("-A")
}

/// `add -A` over the given paths. `-A` is what makes a staging section that
/// contains a deletion work; a plain `add` would fail its pathspec.
pub fn stage_paths(
    root: &str,
    paths: &[String],
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    for path in paths {
        check_path(path, platform)?;
    }
    let mut command = GitCommand::new(root)
        .literal("add")
        .literal("-A")
        .literal("--");
    for path in paths {
        command = command.data(path.clone());
    }
    Ok(command)
}

/// Byte form of [`stage_paths`].
pub fn stage_paths_bytes(
    root: &str,
    paths: &[Vec<u8>],
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    for path in paths {
        check_path_bytes(path, platform)?;
    }
    let mut command = GitCommand::new(root)
        .literal("add")
        .literal("-A")
        .literal("--");
    for path in paths {
        command = command.raw_data(path.clone());
    }
    Ok(command)
}

pub fn add_path(
    root: &str,
    path: &str,
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path(path, platform)?;
    Ok(GitCommand::new(root)
        .literal("add")
        .literal("--")
        .data(path))
}

/// Byte form of [`add_path`].
pub fn add_path_bytes(
    root: &str,
    path: &[u8],
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path_bytes(path, platform)?;
    Ok(GitCommand::new(root)
        .literal("add")
        .literal("--")
        .raw_data(path.to_vec()))
}

pub fn unstage_paths(
    root: &str,
    paths: &[String],
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    for path in paths {
        check_path(path, platform)?;
    }
    let mut command = GitCommand::new(root).literal("reset").literal("--");
    for path in paths {
        command = command.data(path.clone());
    }
    Ok(command)
}

/// Byte form of [`unstage_paths`].
pub fn unstage_paths_bytes(
    root: &str,
    paths: &[Vec<u8>],
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    for path in paths {
        check_path_bytes(path, platform)?;
    }
    let mut command = GitCommand::new(root).literal("reset").literal("--");
    for path in paths {
        command = command.raw_data(path.clone());
    }
    Ok(command)
}

pub fn restore_worktree(
    root: &str,
    path: &str,
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path(path, platform)?;
    Ok(GitCommand::new(root)
        .literal("restore")
        .literal("--worktree")
        .literal("--")
        .data(path))
}

/// Byte form of [`restore_worktree`].
pub fn restore_worktree_bytes(
    root: &str,
    path: &[u8],
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path_bytes(path, platform)?;
    Ok(GitCommand::new(root)
        .literal("restore")
        .literal("--worktree")
        .literal("--")
        .raw_data(path.to_vec()))
}

/// Byte form of `git restore --worktree -- <paths>` for a batch.
pub fn restore_worktree_paths_bytes(
    root: &str,
    paths: &[Vec<u8>],
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    for path in paths {
        check_path_bytes(path, platform)?;
    }
    let mut command = GitCommand::new(root)
        .literal("restore")
        .literal("--worktree")
        .literal("--");
    for path in paths {
        command = command.raw_data(path.clone());
    }
    Ok(command)
}

pub fn clean(
    root: &str,
    path: &str,
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path(path, platform)?;
    Ok(GitCommand::new(root)
        .literal("clean")
        .literal("-f")
        .literal("--")
        .data(path))
}

/// Byte form of [`clean`].
pub fn clean_bytes(
    root: &str,
    path: &[u8],
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path_bytes(path, platform)?;
    Ok(GitCommand::new(root)
        .literal("clean")
        .literal("-f")
        .literal("--")
        .raw_data(path.to_vec()))
}

/// Byte form of `git clean -f -- <paths>` for a batch.
pub fn clean_paths_bytes(
    root: &str,
    paths: &[Vec<u8>],
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    for path in paths {
        check_path_bytes(path, platform)?;
    }
    let mut command = GitCommand::new(root)
        .literal("clean")
        .literal("-f")
        .literal("--");
    for path in paths {
        command = command.raw_data(path.clone());
    }
    Ok(command)
}

/// Resolve a conflict on one side (`git checkout --ours/--theirs -- <path>`).
pub fn checkout_side(
    root: &str,
    side: &str,
    path: &str,
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path(path, platform)?;
    Ok(GitCommand::new(root)
        .literal("checkout")
        .literal(conflict_side_flag(side)?)
        .literal("--")
        .data(path))
}

/// Byte form of [`checkout_side`].
pub fn checkout_side_bytes(
    root: &str,
    side: &str,
    path: &[u8],
    platform: PathPlatform,
) -> Result<GitCommand, GitCommandError> {
    check_path_bytes(path, platform)?;
    Ok(GitCommand::new(root)
        .literal("checkout")
        .literal(conflict_side_flag(side)?)
        .literal("--")
        .raw_data(path.to_vec()))
}

fn conflict_side_flag(side: &str) -> Result<&'static str, GitCommandError> {
    match side {
        "ours" => Ok("--ours"),
        "theirs" => Ok("--theirs"),
        _ => Err(GitCommandError::InvalidRevision(side.to_string())),
    }
}

pub fn switch(root: &str, branch: &str) -> Result<GitCommand, GitCommandError> {
    check_branch(branch)?;
    Ok(GitCommand::new(root)
        .literal("switch")
        .literal("--")
        .data(branch))
}

pub fn switch_create(root: &str, branch: &str) -> Result<GitCommand, GitCommandError> {
    check_branch(branch)?;
    Ok(GitCommand::new(root)
        .literal("switch")
        .literal("-c")
        .data(branch))
}

pub fn branch_delete(root: &str, branch: &str) -> Result<GitCommand, GitCommandError> {
    check_branch(branch)?;
    Ok(GitCommand::new(root)
        .literal("branch")
        .literal("-d")
        .literal("--")
        .data(branch))
}

pub fn push(root: &str) -> GitCommand {
    GitCommand::new(root).literal("push")
}

pub fn push_upstream(root: &str, branch: &str) -> Result<GitCommand, GitCommandError> {
    check_branch(branch)?;
    Ok(GitCommand::new(root)
        .literal("push")
        .literal("-u")
        .literal("origin")
        .data(branch))
}

pub fn pull(root: &str) -> GitCommand {
    GitCommand::new(root)
        .literal("pull")
        .literal("--ff-only")
        .literal("--no-rebase")
        .literal("--no-edit")
}

pub fn fetch(root: &str) -> GitCommand {
    GitCommand::new(root)
        .literal("fetch")
        .literal("--prune")
        .literal("--no-recurse-submodules")
}

pub fn merge_continue(root: &str) -> GitCommand {
    GitCommand::new(root).literal("commit").literal("--no-edit")
}

pub fn rebase_continue(root: &str) -> GitCommand {
    GitCommand::new(root)
        .literal("rebase")
        .literal("--continue")
}

pub fn cherry_pick_continue(root: &str) -> GitCommand {
    GitCommand::new(root)
        .literal("cherry-pick")
        .literal("--continue")
}

pub fn revert_continue(root: &str) -> GitCommand {
    GitCommand::new(root)
        .literal("revert")
        .literal("--continue")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\\''"))
    }

    #[test]
    fn the_two_renderings_come_from_the_same_parts() {
        let command = status("/srv/app");
        assert_eq!(
            command.args(),
            vec![
                "-c",
                "status.relativePaths=true",
                "status",
                "--porcelain=v2",
                "--branch",
                "--untracked-files=all",
                "--ignored=matching"
            ]
        );
        assert_eq!(
            command.shell(quote),
            "git -C '/srv/app' -c status.relativePaths=true status --porcelain=v2 --branch --untracked-files=all --ignored=matching"
        );
        assert_eq!(
            status_raw("/srv/app").args(),
            vec![
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--untracked-files=all",
                "--ignored=matching"
            ]
        );
    }

    #[test]
    fn windows_and_posix_disagree_only_where_they_must() {
        assert!(check_path("src/a.rs", PathPlatform::Windows).is_ok());
        assert!(check_path("src/a.rs", PathPlatform::Posix).is_ok());

        // Drive-absolute, ADS and traversal are refused on Windows.
        for path in ["C:/x", "file:stream", "../x", "src/../x", "\\root"] {
            assert!(
                check_path(path, PathPlatform::Windows).is_err(),
                "{path} should be refused"
            );
        }
        // POSIX file names may contain a colon or a backslash.
        assert!(check_path("notes: draft.txt", PathPlatform::Posix).is_ok());
        assert!(check_path(r"dir\name.txt", PathPlatform::Posix).is_ok());
        assert!(check_path("../x", PathPlatform::Posix).is_err());
        // An option in disguise is refused everywhere.
        assert!(check_path("--upload-pack=x", PathPlatform::Posix).is_err());
        assert!(check_path("", PathPlatform::Posix).is_err());
    }

    #[test]
    fn branch_and_revision_validation_rejects_options_and_bad_refs() {
        assert!(check_branch("feature/login").is_ok());
        for branch in ["-x", "a..b", "a~b", "a:b", "a b", "@", "x.lock", "/x", "x/"] {
            assert!(check_branch(branch).is_err(), "{branch} should be refused");
        }
        assert!(check_revision("HEAD").is_ok());
        assert!(check_revision("HEAD~1").is_ok());
        assert!(check_revision("origin/main").is_ok());
        for revision in ["", "-x", "a..b", "a:b", "a b", "a@{1}"] {
            assert!(
                check_revision(revision).is_err(),
                "{revision} should be refused"
            );
        }
    }

    #[test]
    fn staging_commands_validate_and_quote_each_path() {
        let command = stage_paths(
            "/srv/app",
            &["src/a.rs".to_string(), "old name.rs".to_string()],
            PathPlatform::Posix,
        )
        .unwrap();
        assert_eq!(
            command.shell(quote),
            "git -C '/srv/app' add -A -- 'src/a.rs' 'old name.rs'"
        );
        assert!(stage_paths("/srv/app", &["-oops".to_string()], PathPlatform::Posix).is_err());
        assert_eq!(
            stage_all("/srv/app").shell(quote),
            "git -C '/srv/app' add -A"
        );
    }

    #[test]
    fn raw_path_bytes_reach_the_argv_backend_unchanged() {
        let path = b"bad-\xff-name".to_vec();
        let command =
            stage_paths_bytes("/srv/app", std::slice::from_ref(&path), PathPlatform::Posix)
                .unwrap();
        assert_eq!(
            command.args_bytes(),
            vec![
                b"add".to_vec(),
                b"-A".to_vec(),
                b"--".to_vec(),
                path.clone()
            ]
        );
        // The shell (remote) rendering cannot carry arbitrary bytes, but it
        // must stay usable and documented as lossy.
        assert!(command.shell(quote).contains("bad-"));

        let mut spec = b":./".to_vec();
        spec.extend_from_slice(&path);
        assert_eq!(
            show_file_bytes("/srv/app", None, &path, PathPlatform::Posix)
                .unwrap()
                .args_bytes()
                .last()
                .unwrap(),
            &spec
        );

        // Control bytes and traversal are still refused in byte form.
        assert!(check_path_bytes(b"a\nb", PathPlatform::Posix).is_err());
        assert!(check_path_bytes(b"../x", PathPlatform::Posix).is_err());
        assert!(check_path_bytes(b"-oops", PathPlatform::Posix).is_err());
    }

    #[test]
    fn a_diff_raw_command_asks_for_machine_readable_modes() {
        let command = diff_raw_bytes("/srv/app", b"src/a.rs", true, PathPlatform::Posix).unwrap();
        assert_eq!(
            command.args(),
            vec![
                "diff",
                "--raw",
                "-z",
                "--no-color",
                "--no-ext-diff",
                "--relative",
                "--cached",
                "--",
                "src/a.rs"
            ]
        );
    }

    #[test]
    fn a_remote_diff_requests_a_text_patch_for_both_rename_paths() {
        let command = diff_paths(
            "/srv/app",
            "src/new.rs",
            Some("src/old.rs"),
            true,
            PathPlatform::Posix,
        )
        .unwrap();
        assert_eq!(
            command.args(),
            vec![
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--find-renames",
                "--unified=3",
                "--relative",
                "--cached",
                "--",
                "src/new.rs",
                "src/old.rs"
            ]
        );
        assert_eq!(
            ls_files("/srv/app", "src/new.rs", PathPlatform::Posix)
                .unwrap()
                .args(),
            vec!["ls-files", "--error-unmatch", "--", "src/new.rs"]
        );
    }

    #[test]
    fn show_builds_a_validated_revision_path_spec() {
        assert_eq!(
            show_file("/srv/app", Some("HEAD"), "src/a.rs", PathPlatform::Posix)
                .unwrap()
                .args(),
            vec!["show", "HEAD:./src/a.rs"]
        );
        assert_eq!(
            show_file("/srv/app", None, "src/a.rs", PathPlatform::Posix)
                .unwrap()
                .args(),
            vec!["show", ":./src/a.rs"]
        );
        assert!(show_file("/srv/app", Some("-x"), "src/a.rs", PathPlatform::Posix).is_err());
    }

    #[test]
    fn a_commit_view_asks_for_metadata_and_a_first_parent_patch() {
        assert_eq!(
            show_commit("/srv/app", "abc1234").unwrap().args(),
            vec![
                "show",
                "-m",
                "--first-parent",
                "--no-color",
                "--no-ext-diff",
                "--format=fuller",
                "--patch",
                "abc1234"
            ]
        );
        assert!(show_commit("/srv/app", "--evil").is_err());
    }

    #[test]
    fn commit_flags_and_messages_match_both_backends() {
        let flags = CommitFlags {
            amend: true,
            sign_off: true,
            ..CommitFlags::default()
        };
        assert_eq!(
            flags.message("/srv/app", "it's done").shell(quote),
            "git -C '/srv/app' commit --amend --signoff -m 'it'\\''s done'"
        );
        assert_eq!(
            flags.message("/srv/app", "").shell(quote),
            "git -C '/srv/app' commit --amend --signoff --no-edit"
        );
        assert_eq!(
            flags.file_stdin("/repo").args(),
            vec!["commit", "--quiet", "--amend", "--signoff", "--file", "-"]
        );
    }

    #[test]
    fn chained_commands_keep_the_remote_semantics() {
        let command = shell_and(&[pull("/srv/app"), push("/srv/app")], quote);
        assert_eq!(
            command,
            "git -C '/srv/app' pull --ff-only --no-rebase --no-edit && git -C '/srv/app' push"
        );
        assert_eq!(
            apply("/srv/app", true, true).shell(quote),
            "git -C '/srv/app' apply --cached --whitespace=nowarn --reverse -"
        );
    }

    #[test]
    fn env_wrappers_apply_the_pinned_environment_to_every_command() {
        let read = env_shell(&status("/srv/app"), REMOTE_READ_ENV, quote);
        assert!(read.starts_with("env "), "{read}");
        assert!(read.contains("GIT_OPTIONAL_LOCKS=0"), "{read}");
        assert!(
            read.ends_with("git -C '/srv/app' -c status.relativePaths=true status --porcelain=v2 --branch --untracked-files=all --ignored=matching"),
            "{read}"
        );
        let chain = env_shell_and(
            &[pull("/srv/app"), push("/srv/app")],
            REMOTE_WRITE_ENV,
            quote,
        );
        assert_eq!(chain.matches("env ").count(), 2, "{chain}");
        assert!(chain.contains("GIT_TERMINAL_PROMPT=0"), "{chain}");
        assert!(chain.contains("&& env "), "{chain}");
    }

    #[test]
    fn a_conflict_side_must_be_ours_or_theirs() {
        assert_eq!(
            checkout_side("/srv/app", "ours", "a.txt", PathPlatform::Posix)
                .unwrap()
                .args(),
            vec!["checkout", "--ours", "--", "a.txt"]
        );
        assert!(checkout_side("/srv/app", "--evil", "a.txt", PathPlatform::Posix).is_err());
    }
}
