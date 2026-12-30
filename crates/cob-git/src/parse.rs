//! Git output parsing and lossless workspace-relative path conversion.

use super::{CommitDetail, GitBranch, GitCommit, GitFile, GitOperation, GitStash, GitStatus};
use std::path::PathBuf;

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
pub(super) fn status_path_string(bytes: &[u8]) -> String {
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

pub(super) fn parse_track(track: &str) -> (u32, u32) {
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

pub(super) fn parse_file(xy: &str, path: &str, orig_path: Option<String>) -> Option<GitFile> {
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
