//! Unified patch rendering and parsing for file comparisons and individual hunks.

use super::{DiffHunk, DiffRowKind, FileDiff, GitError, decode_status_path};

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
    pub(super) fn path_bytes(&self) -> Vec<u8> {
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
    /// Unified patch for one hunk, used to revert a staged change in the index.
    pub fn patch_for_hunk(&self, hunk_index: usize) -> Result<String, GitError> {
        if self.binary || self.truncated {
            return Err(GitError::new(
                "binary or truncated diff cannot be reverted by hunk",
            ));
        }
        let hunk = self.hunk(hunk_index)?;
        let old_start = if self.old_exists {
            hunk.old_start() + 1
        } else {
            0
        };
        let old_lines = if self.old_exists { hunk.old_len() } else { 0 };
        let new_start = if self.new_exists {
            hunk.new_start() + 1
        } else {
            0
        };
        let new_lines = if self.new_exists { hunk.new_len() } else { 0 };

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
        for row in &self.rows[hunk.first_row()..hunk.last_row()] {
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

#[cfg(test)]
mod unified_patch_tests {
    use super::{FileDiff, unified_patch};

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
