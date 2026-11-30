//! Code folding for the plain-text editor.
//!
//! Folding is view state, not buffer state: `OpenFile::folded` holds the byte
//! offset of each folded line's first character, and this module derives the
//! foldable ranges from the buffer. Like [`crate::syntax`] it is structural
//! rather than a parser: braces (skipping comments and strings), indentation,
//! Markdown headings/fences and TOML tables. A range is always
//! `start < end`; folding hides the lines after `start` through `end`, and the
//! start line itself stays visible with a placeholder.
//!
//! The range scan is linear and runs once per buffer revision. The display-row
//! projection (which buffer lines are visible) is rebuilt only when the buffer
//! revision or the folded set changes; [`EditorFoldModel`] carries both keys.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;

use super::EditorLineIndex;

/// Lines hidden by one fold, zero-based and inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FoldRange {
    pub(super) start: usize,
    pub(super) end: usize,
}

/// Buffers above these bounds get no fold ranges. The line index already scans
/// the whole buffer on every edit; a second multi-megabyte scan per keystroke
/// is not worth a gutter chevron.
const FOLD_MAX_BYTES: usize = 4 * 1024 * 1024;
const FOLD_MAX_LINES: usize = 50_000;

/// Every foldable range of `text`.
pub(super) fn fold_ranges(language: &str, text: &str, lines: &[Range<usize>]) -> Vec<FoldRange> {
    if lines.len() < 2 || lines.len() > FOLD_MAX_LINES || text.len() > FOLD_MAX_BYTES {
        return Vec::new();
    }
    let mut ranges = indentation_ranges(text, lines);
    match fold_style(language) {
        FoldStyle::Indent => {}
        FoldStyle::Braces(rules) => ranges.extend(brace_ranges(text, lines, rules)),
        FoldStyle::Markdown => ranges.extend(markdown_ranges(text, lines)),
        FoldStyle::Toml => ranges.extend(toml_ranges(text, lines)),
    }
    finish(ranges, lines.len())
}

/// Shift the folded line offsets after the buffer range `start..end` was
/// replaced by `inserted_len` bytes containing `inserted_newlines` newlines.
/// A fold on a line removed by the edit is dropped. Returns whether anything
/// changed, so the caller only bumps its revision when it must.
///
/// Offsets are line starts, so a pure insertion at a fold's own line start
/// keeps the fold on that line; inserting a newline there moves the fold down
/// with the original line.
pub(in crate::app) fn adjust_offsets(
    folded: &mut HashSet<usize>,
    start: usize,
    end: usize,
    inserted_len: usize,
    inserted_newlines: usize,
) -> bool {
    if folded.is_empty() {
        return false;
    }
    let mut next = HashSet::with_capacity(folded.len());
    let mut changed = false;
    if start == end {
        for offset in folded.drain() {
            if offset > start || (offset == start && inserted_newlines > 0) {
                next.insert(offset + inserted_len);
                changed = true;
            } else {
                next.insert(offset);
            }
        }
    } else {
        let removed = end.saturating_sub(start);
        for offset in folded.drain() {
            if offset >= end {
                next.insert(offset - removed + inserted_len);
                changed = true;
            } else if offset > start {
                // The line this fold started on no longer exists.
                changed = true;
            } else {
                next.insert(offset);
            }
        }
    }
    *folded = next;
    changed
}

#[derive(Clone, Copy)]
enum FoldStyle {
    Indent,
    Braces(BraceRules),
    Markdown,
    Toml,
}

fn fold_style(language: &str) -> FoldStyle {
    let c_like = BraceRules {
        line_comment: b"//",
        block_comment: true,
        single_quote: QuoteMode::Short,
        backtick: false,
        rust: false,
        brackets: true,
    };
    match language {
        "rust" => FoldStyle::Braces(BraceRules {
            rust: true,
            single_quote: QuoteMode::None,
            ..c_like
        }),
        "c" | "cpp" | "java" | "go" => FoldStyle::Braces(c_like),
        "css" | "scss" => FoldStyle::Braces(BraceRules {
            single_quote: QuoteMode::Any,
            ..c_like
        }),
        "javascript" | "typescript" => FoldStyle::Braces(BraceRules {
            single_quote: QuoteMode::Any,
            backtick: true,
            ..c_like
        }),
        "json" => FoldStyle::Braces(BraceRules {
            single_quote: QuoteMode::None,
            ..c_like
        }),
        "shell" | "powershell" => FoldStyle::Braces(BraceRules {
            line_comment: b"#",
            block_comment: false,
            single_quote: QuoteMode::Any,
            backtick: false,
            rust: false,
            brackets: false,
        }),
        "markdown" => FoldStyle::Markdown,
        "toml" => FoldStyle::Toml,
        // Python, YAML, HTML/XML, SQL and plain text fold by indentation.
        _ => FoldStyle::Indent,
    }
}

/// Keep one range per start line (the longest) and drop empty/out-of-bounds
/// ranges. Braces and indentation usually agree; when they differ, the outer
/// range is the useful one.
fn finish(ranges: Vec<FoldRange>, line_count: usize) -> Vec<FoldRange> {
    if line_count < 2 {
        return Vec::new();
    }
    let mut by_start: HashMap<usize, usize> = HashMap::new();
    for mut range in ranges {
        if range.start >= line_count {
            continue;
        }
        if range.end >= line_count {
            range.end = line_count - 1;
        }
        if range.end <= range.start {
            continue;
        }
        by_start
            .entry(range.start)
            .and_modify(|end| *end = (*end).max(range.end))
            .or_insert(range.end);
    }
    let mut out: Vec<FoldRange> = by_start
        .into_iter()
        .map(|(start, end)| FoldRange { start, end })
        .collect();
    out.sort_by_key(|range| range.start);
    out
}

/// Leading indentation in columns, or `None` for a blank line. A tab counts as
/// four columns; it is only used to compare depth, never to place text.
fn line_indent(line: &str) -> Option<usize> {
    let mut indent = 0;
    for byte in line.bytes() {
        match byte {
            b' ' => indent += 1,
            b'\t' => indent += 4,
            b'\r' => {}
            _ => return Some(indent),
        }
    }
    None
}

/// Index of the last line with content. Trailing blank lines are never a fold
/// target on their own.
fn last_non_blank(text: &str, lines: &[Range<usize>]) -> usize {
    lines
        .iter()
        .rposition(|range| line_indent(&text[range.clone()]).is_some())
        .unwrap_or(0)
}

fn indentation_ranges(text: &str, lines: &[Range<usize>]) -> Vec<FoldRange> {
    let mut out = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    // The last line with content. Trailing blank lines are not a foldable
    // block; without this every file ending in a newline would grow a chevron
    // on its last line that hides only the empty tail.
    let mut last = 0;
    for (index, range) in lines.iter().enumerate() {
        let Some(indent) = line_indent(&text[range.clone()]) else {
            continue;
        };
        last = index;
        while let Some(&(start, start_indent)) = stack.last() {
            if start_indent < indent {
                break;
            }
            stack.pop();
            if index > start + 1 {
                out.push(FoldRange {
                    start,
                    end: index - 1,
                });
            }
        }
        stack.push((index, indent));
    }
    while let Some((start, _)) = stack.pop() {
        if last > start {
            out.push(FoldRange { start, end: last });
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QuoteMode {
    /// JSON: an apostrophe is not special.
    None,
    /// C-family char literals: short, so an apostrophe without a nearby
    /// closing quote is a C++ digit separator (`1'000`), not a string.
    Short,
    /// JavaScript/CSS/shell strings can be arbitrarily long.
    Any,
}

#[derive(Clone, Copy)]
struct BraceRules {
    line_comment: &'static [u8],
    block_comment: bool,
    single_quote: QuoteMode,
    backtick: bool,
    rust: bool,
    brackets: bool,
}

fn brace_ranges(text: &str, lines: &[Range<usize>], rules: BraceRules) -> Vec<FoldRange> {
    let mut out = Vec::new();
    let mut stack: Vec<(u8, usize)> = Vec::new();
    let mut block_comment = false;
    let mut template = false;
    for (line_no, range) in lines.iter().enumerate() {
        let bytes = text[range.clone()].as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let byte = bytes[i];
            if block_comment {
                if byte == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    block_comment = false;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if template {
                if byte == b'\\' {
                    i += 2;
                } else {
                    if byte == b'`' {
                        template = false;
                    }
                    i += 1;
                }
                continue;
            }
            if has_prefix(bytes, i, rules.line_comment) {
                break;
            }
            if rules.block_comment && byte == b'/' && bytes.get(i + 1) == Some(&b'*') {
                block_comment = true;
                i += 2;
                continue;
            }
            if byte == b'"' {
                i = skip_quoted(bytes, i, b'"');
                continue;
            }
            if byte == b'\'' {
                if rules.rust {
                    if let Some(end) = rust_char_end(bytes, i) {
                        i = end;
                    } else {
                        i += 1;
                    }
                } else {
                    match rules.single_quote {
                        QuoteMode::None => i += 1,
                        QuoteMode::Any => i = skip_quoted(bytes, i, b'\''),
                        QuoteMode::Short => {
                            i = short_char_end(bytes, i, b'\'').unwrap_or(i + 1);
                        }
                    }
                }
                continue;
            }
            if rules.backtick && byte == b'`' {
                template = true;
                i += 1;
                continue;
            }
            if rules.rust
                && byte == b'r'
                && let Some(end) = rust_raw_end(bytes, i)
            {
                i = end;
                continue;
            }
            match byte {
                b'{' => {
                    stack.push((byte, line_no));
                    i += 1;
                }
                b'[' if rules.brackets => {
                    stack.push((byte, line_no));
                    i += 1;
                }
                b'}' | b']' => {
                    let opener = if byte == b'}' { b'{' } else { b'[' };
                    if let Some(position) = stack.iter().rposition(|(open, _)| *open == opener) {
                        let (_, start) = stack[position];
                        // A mismatched inner opener can never close now.
                        stack.truncate(position);
                        if line_no > start {
                            out.push(FoldRange {
                                start,
                                end: line_no,
                            });
                        }
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }
    }
    out
}

fn has_prefix(bytes: &[u8], at: usize, prefix: &[u8]) -> bool {
    !prefix.is_empty() && bytes.get(at..at + prefix.len()) == Some(prefix)
}

fn skip_quoted(bytes: &[u8], mut at: usize, quote: u8) -> usize {
    at += 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            byte if byte == quote => return at + 1,
            _ => at += 1,
        }
    }
    at
}

/// End of a short char literal (C/C++/Java/Go) at `at`, or `None` when no
/// closing quote follows within a literal's length. C++ digit separators
/// (`1'000`) have no closing quote and must not swallow the rest of the line.
fn short_char_end(bytes: &[u8], at: usize, quote: u8) -> Option<usize> {
    let mut cursor = at + 1;
    let limit = (cursor + 12).min(bytes.len());
    while cursor < limit {
        match bytes[cursor] {
            b'\\' => cursor += 2,
            byte if byte == quote => return Some(cursor + 1),
            _ => cursor += 1,
        }
    }
    None
}

/// End of a Rust character literal at `at`, or `None` when the apostrophe opens
/// a lifetime (`'a`) rather than a literal. Lifetimes are not strings; treating
/// them as one would swallow every brace up to the next apostrophe.
fn rust_char_end(bytes: &[u8], at: usize) -> Option<usize> {
    let mut cursor = at + 1;
    let first = *bytes.get(cursor)?;
    if first == b'\\' {
        // `'\n'`, `'\u{1F600}'`: the escape may contain braces, so find the
        // closing quote directly instead of counting bytes.
        let limit = (cursor + 12).min(bytes.len());
        cursor += 1;
        while cursor < limit {
            if bytes[cursor] == b'\'' {
                return Some(cursor + 1);
            }
            cursor += 1;
        }
        return None;
    }
    let width = if first < 0x80 {
        1
    } else if first >> 5 == 0b110 {
        2
    } else if first >> 4 == 0b1110 {
        3
    } else {
        4
    };
    cursor += width;
    (bytes.get(cursor) == Some(&b'\'')).then_some(cursor + 1)
}

/// End of a Rust raw string (`r"…"`, `r#"…"#`) at `at`, or `None`.
fn rust_raw_end(bytes: &[u8], at: usize) -> Option<usize> {
    let mut cursor = at + 1;
    let mut hashes = 0;
    while bytes.get(cursor) == Some(&b'#') {
        hashes += 1;
        cursor += 1;
    }
    if bytes.get(cursor) != Some(&b'"') {
        return None;
    }
    cursor += 1;
    while cursor < bytes.len() {
        if bytes[cursor] == b'"' {
            let mut seen = 0;
            while seen < hashes && bytes.get(cursor + 1 + seen) == Some(&b'#') {
                seen += 1;
            }
            if seen == hashes {
                return Some(cursor + 1 + hashes);
            }
        }
        cursor += 1;
    }
    Some(bytes.len())
}

fn markdown_ranges(text: &str, lines: &[Range<usize>]) -> Vec<FoldRange> {
    let mut out = Vec::new();
    let mut headings: Vec<(usize, usize)> = Vec::new();
    let mut fence: Option<(usize, u8, usize)> = None;
    for (index, range) in lines.iter().enumerate() {
        let trimmed = text[range.clone()].trim_start();
        if let Some((start, marker, count)) = fence {
            if fence_closes(trimmed, marker, count) {
                out.push(FoldRange { start, end: index });
                fence = None;
            }
            continue;
        }
        if let Some((marker, count)) = fence_opens(trimmed) {
            // A fence opener may carry an info string (```rust).
            fence = Some((index, marker, count));
            continue;
        }
        let Some(level) = heading_level(trimmed) else {
            continue;
        };
        while let Some(&(start, start_level)) = headings.last() {
            if start_level < level {
                break;
            }
            headings.pop();
            if index > start + 1 {
                out.push(FoldRange {
                    start,
                    end: index - 1,
                });
            }
        }
        headings.push((index, level));
    }
    let last = last_non_blank(text, lines);
    for (start, _) in headings {
        if last > start {
            out.push(FoldRange { start, end: last });
        }
    }
    out
}

/// Three or more backticks/tildes at the start of a line. The opener may carry
/// an info string; the closer must be bare.
fn fence_marker(trimmed: &str) -> Option<(u8, usize)> {
    let marker = *trimmed.as_bytes().first()?;
    if marker != b'`' && marker != b'~' {
        return None;
    }
    let count = trimmed.bytes().take_while(|byte| *byte == marker).count();
    (count >= 3).then_some((marker, count))
}

fn fence_opens(trimmed: &str) -> Option<(u8, usize)> {
    fence_marker(trimmed)
}

fn fence_closes(trimmed: &str, marker: u8, opening: usize) -> bool {
    fence_marker(trimmed).is_some_and(|(found, count)| {
        found == marker && count >= opening && trimmed[count..].trim().is_empty()
    })
}

fn heading_level(trimmed: &str) -> Option<usize> {
    let count = trimmed.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&count) {
        return None;
    }
    match trimmed.as_bytes().get(count) {
        None | Some(b' ') | Some(b'\t') | Some(b'\r') => Some(count),
        _ => None,
    }
}

fn toml_ranges(text: &str, lines: &[Range<usize>]) -> Vec<FoldRange> {
    let headers: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, range)| text[(*range).clone()].trim_start().starts_with('['))
        .map(|(index, _)| index)
        .collect();
    let mut out = Vec::new();
    for pair in headers.windows(2) {
        let start = pair[0];
        let end = pair[1] - 1;
        if end > start {
            out.push(FoldRange { start, end });
        }
    }
    if let Some(&start) = headers.last() {
        let end = last_non_blank(text, lines);
        if end > start {
            out.push(FoldRange { start, end });
        }
    }
    out
}

/// A buffer revision's foldable ranges plus the buffer lines that are visible
/// with one particular folded set.
pub(in crate::app) struct EditorFoldModel {
    pub(super) tab: u64,
    pub(super) version: u64,
    pub(super) language: String,
    pub(super) fold_revision: u64,
    pub(super) ranges: Rc<Vec<FoldRange>>,
    pub(super) rows: Rc<Vec<usize>>,
    ends: Rc<HashMap<usize, usize>>,
    lines: Rc<EditorLineIndex>,
}

impl EditorFoldModel {
    pub(super) fn build(
        lines: Rc<EditorLineIndex>,
        tab: u64,
        version: u64,
        language: &str,
        fold_revision: u64,
        text: &str,
        folded: &HashSet<usize>,
    ) -> Self {
        let ranges = fold_ranges(language, text, &lines.ranges);
        let ends: HashMap<usize, usize> = ranges
            .iter()
            .map(|range| (range.start, range.end))
            .collect();
        let mut model = Self {
            tab,
            version,
            language: language.to_string(),
            fold_revision,
            ranges: Rc::new(ranges),
            rows: Rc::new(Vec::new()),
            ends: Rc::new(ends),
            lines,
        };
        model.rows = Rc::new(model.build_rows(folded));
        model
    }

    /// Reuse the range scan for a new folded set.
    pub(super) fn with_folds(&self, folded: &HashSet<usize>, fold_revision: u64) -> Self {
        Self {
            tab: self.tab,
            version: self.version,
            language: self.language.clone(),
            fold_revision,
            ranges: self.ranges.clone(),
            rows: Rc::new(self.build_rows(folded)),
            ends: self.ends.clone(),
            lines: self.lines.clone(),
        }
    }

    fn build_rows(&self, folded: &HashSet<usize>) -> Vec<usize> {
        let line_count = self.lines.len();
        let mut rows = Vec::with_capacity(line_count);
        let mut line = 0;
        while line < line_count {
            rows.push(line);
            let folded_here = self
                .ends
                .get(&line)
                .is_some_and(|_| folded.contains(&self.line_start(line).unwrap_or(usize::MAX)));
            if folded_here {
                line = self.ends[&line] + 1;
            } else {
                line += 1;
            }
        }
        rows
    }

    pub(super) fn line_start(&self, line: usize) -> Option<usize> {
        self.lines.range(line).map(|range| range.start)
    }

    pub(super) fn range_for(&self, line: usize) -> Option<FoldRange> {
        self.ends.get(&line).map(|end| FoldRange {
            start: line,
            end: *end,
        })
    }

    pub(super) fn is_foldable(&self, line: usize) -> bool {
        self.ends.contains_key(&line)
    }

    pub(super) fn is_folded(&self, line: usize, folded: &HashSet<usize>) -> bool {
        self.range_for(line).is_some()
            && self
                .line_start(line)
                .is_some_and(|offset| folded.contains(&offset))
    }

    /// Display row of `line`; a hidden line maps to the fold's start row.
    pub(super) fn row_for_line(&self, line: usize) -> usize {
        if self.rows.is_empty() {
            return 0;
        }
        match self.rows.binary_search(&line) {
            Ok(index) => index,
            Err(index) => index.saturating_sub(1),
        }
    }

    pub(super) fn line_is_hidden(&self, line: usize) -> bool {
        self.rows.binary_search(&line).is_err()
    }

    /// Innermost range containing `line` (a start line contains itself).
    pub(super) fn containing_range(&self, line: usize) -> Option<FoldRange> {
        let mut index = self.ranges.partition_point(|range| range.start <= line);
        while index > 0 {
            index -= 1;
            let range = self.ranges[index];
            if range.end >= line {
                return Some(range);
            }
        }
        None
    }

    /// Folded offsets of every range hiding `line` from the outside in. A fold
    /// whose start line is `line` itself is not included: that line is visible.
    pub(super) fn folded_offsets_containing(
        &self,
        line: usize,
        folded: &HashSet<usize>,
    ) -> Vec<usize> {
        self.ranges
            .iter()
            .filter(|range| range.start < line && line <= range.end)
            .filter_map(|range| {
                let offset = self.line_start(range.start)?;
                folded.contains(&offset).then_some(offset)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line_ranges(text: &str) -> Vec<Range<usize>> {
        let mut ranges = Vec::new();
        let mut start = 0;
        for (index, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                ranges.push(start..index);
                start = index + 1;
            }
        }
        ranges.push(start..text.len());
        ranges
    }

    #[test]
    fn braces_ignore_strings_and_comments() {
        let text = "fn main() {\nlet s = \"{\";\n// }\nif x {\ny();\n}\n}\n";
        let ranges = fold_ranges("rust", text, &line_ranges(text));
        assert!(ranges.contains(&FoldRange { start: 0, end: 6 }));
        assert!(ranges.contains(&FoldRange { start: 3, end: 5 }));
        assert!(
            !ranges.iter().any(|range| range.start == 1),
            "a brace inside a string is not an opener: {ranges:?}"
        );
    }

    #[test]
    fn rust_raw_strings_and_char_literals_do_not_open_folds() {
        let text = "fn f() {\nlet a = r#\"{\"#;\nlet b = '{';\nlet c: &'static str = \"}\";\n}\n";
        let ranges = fold_ranges("rust", text, &line_ranges(text));
        assert_eq!(ranges, vec![FoldRange { start: 0, end: 4 }]);
    }

    #[test]
    fn cpp_digit_separator_does_not_swallow_braces() {
        let text = "void f() {\nint x = 1'000;\nif (x) {\ny();\n}\n}\n";
        let ranges = fold_ranges("cpp", text, &line_ranges(text));
        assert!(
            ranges.contains(&FoldRange { start: 0, end: 5 }),
            "{ranges:?}"
        );
        assert!(
            ranges.contains(&FoldRange { start: 2, end: 4 }),
            "{ranges:?}"
        );
    }

    #[test]
    fn trailing_blank_lines_do_not_create_a_fold() {
        let text = "fn f() {\n    x();\n}\n\n\n";
        let ranges = fold_ranges("rust", text, &line_ranges(text));
        assert_eq!(ranges, vec![FoldRange { start: 0, end: 2 }]);
    }

    #[test]
    fn indentation_folds_python_blocks() {
        let text = "def f():\n    if x:\n        y()\n    z()\nw()\n";
        let ranges = fold_ranges("python", text, &line_ranges(text));
        assert!(ranges.contains(&FoldRange { start: 0, end: 3 }));
        assert!(ranges.contains(&FoldRange { start: 1, end: 2 }));
    }

    #[test]
    fn markdown_headings_and_fences_fold() {
        let text = "# A\ntext\n## B\nmore\n```rust\ncode\n```\n# C\n";
        let ranges = fold_ranges("markdown", text, &line_ranges(text));
        assert!(ranges.contains(&FoldRange { start: 0, end: 6 }));
        assert!(ranges.contains(&FoldRange { start: 2, end: 6 }));
        assert!(ranges.contains(&FoldRange { start: 4, end: 6 }));
    }

    #[test]
    fn four_backtick_fence_ignores_three_backtick_lines() {
        let text = "# A\n````\n```\ncode\n````\n";
        let ranges = fold_ranges("markdown", text, &line_ranges(text));
        assert!(
            ranges.contains(&FoldRange { start: 1, end: 4 }),
            "{ranges:?}"
        );
    }

    #[test]
    fn toml_tables_fold_to_the_next_header() {
        let text = "[a]\nx = 1\n[b]\ny = 2\nz = 3\n";
        let ranges = fold_ranges("toml", text, &line_ranges(text));
        // The trailing empty line after the final newline is not folded: only
        // the table's content belongs to the range.
        assert_eq!(
            ranges,
            vec![
                FoldRange { start: 0, end: 1 },
                FoldRange { start: 2, end: 4 },
            ]
        );
    }

    #[test]
    fn display_rows_skip_folded_ranges() {
        let text = "a\nb\nc\nd\ne\n";
        let lines = Rc::new(EditorLineIndex::new(text, 1, 1, 100));
        let mut folded = HashSet::new();
        folded.insert(lines.range(0).unwrap().start);
        let model = EditorFoldModel::build(lines, 1, 1, "text", 1, text, &folded);
        assert_eq!(*model.rows, vec![0, 1, 2, 3, 4, 5]);
        // "text" has no ranges, so a stale folded offset hides nothing.
        assert!(!model.line_is_hidden(1));
    }

    #[test]
    fn folded_rows_hide_the_range_and_map_hidden_lines_to_the_start() {
        let text = "a\n{\nb\n}\nc\n";
        let lines = Rc::new(EditorLineIndex::new(text, 1, 1, 100));
        let mut folded = HashSet::new();
        folded.insert(lines.range(1).unwrap().start);
        let model = EditorFoldModel::build(lines, 1, 1, "json", 1, text, &folded);
        assert_eq!(*model.rows, vec![0, 1, 4, 5]);
        assert!(model.line_is_hidden(2));
        assert_eq!(model.row_for_line(2), 1);
        assert_eq!(model.row_for_line(4), 2);
    }

    #[test]
    fn edits_shift_and_drop_folds() {
        let mut folded: HashSet<usize> = [100, 200].into_iter().collect();
        assert!(adjust_offsets(&mut folded, 50, 50, 10, 0));
        assert_eq!(folded, [110, 210].into_iter().collect());

        // Typing at a line's start keeps the fold on that line.
        let mut folded: HashSet<usize> = [110].into_iter().collect();
        assert!(!adjust_offsets(&mut folded, 110, 110, 1, 0));
        assert_eq!(folded, [110].into_iter().collect());

        // Enter at the line start moves the fold down with the line.
        assert!(adjust_offsets(&mut folded, 110, 110, 1, 1));
        assert_eq!(folded, [111].into_iter().collect());

        // Removing a folded line's start drops that fold and shifts later ones.
        let mut folded: HashSet<usize> = [111, 211].into_iter().collect();
        assert!(adjust_offsets(&mut folded, 100, 120, 0, 0));
        assert_eq!(folded, [191].into_iter().collect());
    }
}
