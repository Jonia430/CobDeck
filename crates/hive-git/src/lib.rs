//! Workspace-scoped Git status and mutations.
//!
//! All commands are argv-based, run with a pinned environment, and pass paths
//! after `--`. Commit messages and pathspecs go through stdin where possible.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const DIFF_LIMIT: usize = 2 * 1024 * 1024;

/// Spawn Git without flashing a console window behind the GUI app on Windows.
fn git_command() -> Command {
    let mut command = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[derive(Clone, Debug)]
pub struct GitError(pub String);

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GitError {}

#[derive(Clone, Debug)]
pub struct GitFile {
    pub path: String,
    pub orig_path: Option<String>,
    pub index: char,
    pub worktree: char,
    pub staged: bool,
    pub unstaged: bool,
    pub kind: String,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct GitStatus {
    pub is_repo: bool,
    pub root: PathBuf,
    pub branch: String,
    pub ahead: u32,
    pub behind: u32,
    pub files: Vec<GitFile>,
    pub error: Option<String>,
}

impl GitStatus {
    pub fn staged(&self) -> impl Iterator<Item = &GitFile> {
        self.files.iter().filter(|file| file.staged)
    }

    pub fn unstaged(&self) -> impl Iterator<Item = &GitFile> {
        self.files.iter().filter(|file| file.unstaged)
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
pub struct GitHunk {
    pub header: String,
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct GitCommit {
    pub hash: String,
    pub author: String,
    pub date: String,
    pub subject: String,
}

pub struct GitRepo {
    root: PathBuf,
}

impl GitRepo {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, GitError> {
        let root = root.into();
        let root = std::fs::canonicalize(&root)
            .map_err(|error| GitError(format!("workspace unavailable: {error}")))?;
        let repo = Self { root };
        let inside = repo.run(&["rev-parse", "--is-inside-work-tree"])?;
        if inside.trim() != "true" {
            return Err(GitError("not a git work tree".to_string()));
        }
        Ok(repo)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn status(&self) -> Result<GitStatus, GitError> {
        let output = self.run(&["status", "--porcelain=v2", "--branch"])?;
        Ok(parse_status(&output, self.root.clone()))
    }

    pub fn diff(&self, path: &str, staged: bool) -> Result<GitDiff, GitError> {
        check_rel(path)?;
        let mut args = vec![
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--unified=3",
            "--relative",
        ];
        if staged {
            args.push("--cached");
        }
        args.push("--");
        args.push(path);
        let output = self.run(&args)?;
        let bytes = output.as_bytes();
        let binary = bytes.iter().any(|byte| *byte == 0);
        let truncated = bytes.len() > DIFF_LIMIT;
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(DIFF_LIMIT)]).to_string();
        Ok(GitDiff {
            path: path.to_string(),
            staged,
            text,
            binary,
            truncated,
        })
    }

    pub fn stage(&self, paths: &[String]) -> Result<(), GitError> {
        self.mutate_paths("add", paths)
    }

    pub fn diff_hunks(&self, path: &str, staged: bool) -> Result<Vec<GitHunk>, GitError> {
        check_rel(path)?;
        let mut args = vec![
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--unified=3",
            "--relative",
        ];
        if staged {
            args.push("--cached");
        }
        args.push("--");
        args.push(path);
        let output = self.run(&args)?;
        Ok(parse_hunks(&output))
    }

    pub fn stage_hunk(&self, path: &str, hunk: &GitHunk, reverse: bool) -> Result<(), GitError> {
        check_rel(path)?;
        let patch = format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n{}\n{}",
            hunk.header, hunk.body
        );
        let mut args = vec!["apply", "--cached", "--whitespace=nowarn"];
        if reverse {
            args.push("--reverse");
        }
        args.push("-");
        self.run_stdin(&args, &patch).map(|_| ())
    }

    pub fn unstage(&self, paths: &[String]) -> Result<(), GitError> {
        self.mutate_paths("reset", paths)
    }

    pub fn stage_all(&self) -> Result<(), GitError> {
        self.run(&["add", "-A", "--", "."]).map(|_| ())
    }

    pub fn unstage_all(&self) -> Result<(), GitError> {
        match self.run(&["reset", "--", "."]) {
            Ok(_) => Ok(()),
            Err(_) => self.run(&["rm", "--cached", "-r", "--", "."]).map(|_| ()),
        }
    }

    pub fn commit(&self, message: &str) -> Result<String, GitError> {
        let message = message.trim();
        if message.is_empty() || message.chars().count() > 10_000 {
            return Err(GitError("commit message is empty or too long".to_string()));
        }
        self.run_stdin(&["commit", "-F", "-"], message)
    }

    pub fn discard(&self, paths: &[String]) -> Result<(), GitError> {
        for path in paths {
            check_rel(path)?;
        }
        let status = self.status()?;
        let mut tracked = Vec::new();
        let mut untracked = Vec::new();
        for path in paths {
            if status
                .files
                .iter()
                .find(|file| &file.path == path)
                .is_some_and(|file| file.index == '?')
            {
                untracked.push(path.clone());
            } else {
                tracked.push(path.clone());
            }
        }
        if !tracked.is_empty() {
            let mut args = vec!["restore", "--worktree", "--"];
            args.extend(tracked.iter().map(String::as_str));
            self.run(&args)?;
        }
        if !untracked.is_empty() {
            let mut args = vec!["clean", "-f", "--"];
            args.extend(untracked.iter().map(String::as_str));
            self.run(&args)?;
        }
        Ok(())
    }

    pub fn branches(&self) -> Result<Vec<String>, GitError> {
        let output = self.run(&["for-each-ref", "--format=%(refname:short)", "refs/heads"])?;
        Ok(parse_branches(&output))
    }

    pub fn switch_branch(&self, branch: &str) -> Result<(), GitError> {
        if branch.is_empty()
            || branch.starts_with('-')
            || branch.contains("..")
            || branch.contains("@{")
            || branch
                .chars()
                .any(|ch| ch.is_control() || " ~^:?*[\\".contains(ch))
        {
            return Err(GitError("invalid branch name".to_string()));
        }
        self.run(&["switch", "--", branch]).map(|_| ())
    }

    pub fn fetch(&self) -> Result<String, GitError> {
        self.run(&["fetch", "--prune", "--no-recurse-submodules"])
    }

    pub fn pull(&self) -> Result<String, GitError> {
        self.run(&["pull", "--ff-only", "--no-rebase", "--no-edit"])
    }

    pub fn push(&self) -> Result<String, GitError> {
        match self.run(&["push"]) {
            Ok(output) => Ok(output),
            Err(error) => {
                let branch = self
                    .run(&["rev-parse", "--abbrev-ref", "HEAD"])
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if branch.is_empty() || branch == "HEAD" {
                    return Err(error);
                }
                self.run(&["push", "-u", "origin", &branch])
            }
        }
    }

    pub fn log(&self, limit: usize) -> Result<Vec<GitCommit>, GitError> {
        let count = limit.clamp(1, 100).to_string();
        let output = self.run(&[
            "log",
            "-n",
            &count,
            "--format=%h%x09%an%x09%ad%x09%s",
            "--date=short",
        ])?;
        Ok(parse_log(&output))
    }

    pub fn show(&self, revision: &str) -> Result<String, GitError> {
        if revision != "HEAD"
            && (revision.len() < 4
                || revision.len() > 40
                || !revision.chars().all(|ch| ch.is_ascii_hexdigit()))
        {
            return Err(GitError(format!("invalid revision: {revision}")));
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

    fn mutate_paths(&self, command: &str, paths: &[String]) -> Result<(), GitError> {
        if paths.is_empty() {
            return Ok(());
        }
        for path in paths {
            check_rel(path)?;
        }
        let mut args = vec![command, "--"];
        args.extend(paths.iter().map(String::as_str));
        self.run(&args).map(|_| ())
    }

    fn run(&self, args: &[&str]) -> Result<String, GitError> {
        let mut command = git_command();
        command
            .arg("-C")
            .arg(&self.root)
            .args(args)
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
            .env("GIT_LITERAL_PATHSPECS", "1");
        let output = command
            .output()
            .map_err(|error| GitError(format!("git not available: {error}")))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).to_string())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            Err(GitError(if stderr.is_empty() { stdout } else { stderr }))
        }
    }

    fn run_stdin(&self, args: &[&str], input: &str) -> Result<String, GitError> {
        let mut command = git_command();
        command
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "")
            .env("GIT_PAGER", "cat")
            .env("GIT_MERGE_AUTOEDIT", "no")
            .env("GIT_LITERAL_PATHSPECS", "1");
        let mut child = command
            .spawn()
            .map_err(|error| GitError(format!("git not available: {error}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(input.as_bytes())
                .map_err(|error| GitError(error.to_string()))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|error| GitError(error.to_string()))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).to_string())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(GitError(if stderr.is_empty() {
                "git command failed".to_string()
            } else {
                stderr
            }))
        }
    }
}

pub fn parse_hunks(text: &str) -> Vec<GitHunk> {
    let mut hunks = Vec::new();
    let mut current: Option<GitHunk> = None;
    for line in text.lines() {
        if line.starts_with("@@") {
            if let Some(hunk) = current.take() {
                hunks.push(hunk);
            }
            let (old_start, old_lines, new_start, new_lines) = parse_hunk_range(line);
            current = Some(GitHunk {
                header: line.to_string(),
                old_start,
                old_lines,
                new_start,
                new_lines,
                body: String::new(),
            });
        } else if let Some(hunk) = current.as_mut() {
            if line.starts_with(' ')
                || line.starts_with('+')
                || line.starts_with('-')
                || line.starts_with('\\')
            {
                hunk.body.push_str(line);
                hunk.body.push('\n');
            }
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

/// Parse `git status --porcelain=v2 --branch` output. Shared by local and
/// remote sessions so both panels behave identically.
pub fn parse_status(output: &str, root: PathBuf) -> GitStatus {
    let mut status = GitStatus {
        is_repo: true,
        root,
        branch: "detached".to_string(),
        ahead: 0,
        behind: 0,
        files: Vec::new(),
        error: None,
    };
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            status.branch = rest.trim().to_string();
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
        if line.starts_with("1 ") {
            let fields: Vec<&str> = line.splitn(9, ' ').collect();
            if fields.len() == 9 {
                if let Some(file) = parse_file(fields[1], fields[8], None) {
                    status.files.push(file);
                }
            }
        } else if line.starts_with("2 ") {
            let fields: Vec<&str> = line.splitn(9, ' ').collect();
            if fields.len() == 9 {
                let (path, orig) = fields[8]
                    .split_once('\t')
                    .map(|(path, orig)| (path, Some(orig.to_string())))
                    .unwrap_or((fields[8], None));
                if let Some(file) = parse_file(fields[1], path, orig) {
                    status.files.push(file);
                }
            }
        } else if line.starts_with("u ") {
            let fields: Vec<&str> = line.splitn(11, ' ').collect();
            if fields.len() == 11 {
                if let Some(file) = parse_file("UU", fields[10], None) {
                    status.files.push(file);
                }
            }
        } else if let Some(path) = line.strip_prefix("? ") {
            status.files.push(GitFile {
                path: path.to_string(),
                orig_path: None,
                index: '?',
                worktree: '?',
                staged: false,
                unstaged: true,
                kind: "untracked".to_string(),
                label: "U".to_string(),
            });
        }
    }
    status
}

pub fn parse_branches(output: &str) -> Vec<String> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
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
        'U' => "U",
        'T' => "T",
        '?' => "U",
        _ => "M",
    };
    let kind = match label {
        "M" => "modified",
        "A" => "added",
        "D" => "deleted",
        "R" => "renamed",
        "C" => "copied",
        "U" => "conflict",
        "T" => "typechange",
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

fn check_rel(path: &str) -> Result<(), GitError> {
    if path.is_empty()
        || path.starts_with('-')
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.contains('\0')
        || path.split(['/', '\\']).any(|part| part == "..")
    {
        return Err(GitError(format!("unsafe git path: {path}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_repo(name: &str) -> Option<(PathBuf, GitRepo)> {
        let dir = std::env::temp_dir().join(format!(
            "hive-git-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).ok()?;
        let run = |args: &[&str]| {
            git_command()
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .ok()
                .filter(|output| output.status.success())
        };
        run(&["init"]).or_else(|| run(&["init", "-b", "main"]))?;
        run(&["config", "user.email", "test@example.com"])?;
        run(&["config", "user.name", "Test"])?;
        std::fs::write(dir.join("a.txt"), "one\n").ok()?;
        run(&["add", "a.txt"])?;
        run(&["commit", "-m", "initial"])?;
        let repo = GitRepo::new(&dir).ok()?;
        Some((dir, repo))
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
        repo.stage_hunk("a.txt", &hunks[0], false).unwrap();
        let cached = repo.run(&["diff", "--cached"]).unwrap();
        assert!(cached.contains("+line two"));
        assert!(!cached.contains("+line eighteen"));
        repo.stage_hunk("a.txt", &hunks[0], true).unwrap();
        let cached = repo.run(&["diff", "--cached"]).unwrap();
        assert!(!cached.contains("+line two"));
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
        assert!(check_rel("../x").is_err());
        assert!(check_rel("-rf").is_err());
        assert!(check_rel("/etc/passwd").is_err());
        assert!(check_rel("src/main.rs").is_ok());
    }
}
