//! Two-sided diff model, text normalization, hunk alignment and editor line changes.

use super::{GitError, review};

/// Lines of context shown around each change, matching Git's default.
const CONTEXT_LINES: usize = 3;

const UTF8_BOM: &[u8] = &[0xef, 0xbb, 0xbf];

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

        if diff.truncated {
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
        let (rows, hunks) = build_aligned_diff(&self.old_lines, &self.new_lines);
        let (additions, deletions) = count_diff_rows(&rows);
        self.additions = additions;
        self.deletions = deletions;
        self.rows = rows;
        self.hunks = hunks;
    }

    pub(super) fn hunk(&self, index: usize) -> Result<&DiffHunk, GitError> {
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

#[derive(Default)]
struct DecodedText {
    lines: Vec<String>,
    ends_with_newline: bool,
    crlf: bool,
    bom: bool,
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

/// The editor's quick diff compares BOM-free text with LF separators.
pub(super) fn normalized_text(bytes: &[u8]) -> Option<String> {
    decode_text(bytes).map(|decoded| {
        let mut text = decoded.lines.join("\n");
        if decoded.ends_with_newline {
            text.push('\n');
        }
        text
    })
}

#[cfg(test)]
mod quick_diff_tests {
    use super::{ChangeKind, LineChange, changed_lines};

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
