//! One row alignment shared by the two editors. Blank rows exist only in
//! their display maps. Neither editor's buffer contains synthetic lines.
use gpui_kit::component::input::FoldRange;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub sides: [Option<usize>; 2],
    pub changed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Source {
    pub text: [String; 2],
    pub exists: [bool; 2],
    pub rows: Vec<Row>,
    /// Row of the first change for each real (actionable) @@ header.
    pub hunks: Vec<usize>,
    /// Corresponding zero-based fold candidates on each side.
    pub folds: Vec<[FoldRange; 2]>,
    pub counts: [usize; 2],
}

impl Source {
    /// Recompute only display data while the user types. The host's hunk
    /// revision remains authoritative for stage, unstage and discard.
    pub fn edited(&self, text: String) -> Option<Self> {
        let diff = cob_git::FileDiff::build(
            "",
            "",
            false,
            self.exists[0].then_some(self.text[0].as_bytes()),
            Some(text.as_bytes()),
            false,
        );
        if diff.binary || diff.truncated {
            return None;
        }
        let mut source = Source {
            text: [self.text[0].clone(), text],
            exists: [self.exists[0], true],
            rows: diff
                .rows
                .iter()
                .map(|row| Row {
                    sides: [row.old_line, row.new_line].map(|line| line.map(|n| n - 1)),
                    changed: row.kind != cob_git::DiffRowKind::Context,
                })
                .collect(),
            hunks: diff.hunks.iter().map(|h| h.first_change_row()).collect(),
            counts: [diff.deletions, diff.additions],
            ..Default::default()
        };
        source.index_folds();
        Some(source)
    }

    /// Only called for the complete single-file patch produced by cob-git.
    /// All numbering is checked so a partial or out-of-order patch cannot
    /// accidentally become an editable buffer.
    pub fn parse(patch: &str, final_lf: [bool; 2]) -> Option<Self> {
        let mut lines = patch.split_terminator('\n');
        let mut source = Source {
            exists: [
                lines.next()?.strip_prefix("--- ")? != "/dev/null",
                lines.next()?.strip_prefix("+++ ")? != "/dev/null",
            ],
            ..Default::default()
        };
        let mut cursor = [0usize; 2];
        let mut expected_end = [0usize; 2];
        let mut changed = [0usize; 2];
        let mut next_hunk = false;
        let mut header = false;
        for line in lines {
            if let Some(spec) = line.strip_prefix("@@ -") {
                if next_hunk || cursor != expected_end {
                    return None;
                }
                source.flush_changes(cursor, &mut changed);
                let (old, rest) = spec.split_once(" +")?;
                let (new, _) = rest.split_once(" @@")?;
                for (i, part) in [old, new].into_iter().enumerate() {
                    let (start, len) = part.split_once(',')?;
                    let start = start.parse::<usize>().ok()?;
                    let len = len.parse::<usize>().ok()?;
                    if start != cursor[i] + usize::from(source.exists[i])
                        || (!source.exists[i] && len != 0)
                    {
                        return None;
                    }
                    expected_end[i] = cursor[i].checked_add(len)?;
                }
                next_hunk = true;
                header = true;
                continue;
            }
            if !header {
                return None;
            }
            let (prefix, value) = line.split_at_checked(1)?;
            if prefix == " " {
                source.flush_changes(cursor, &mut changed);
                source.rows.push(Row {
                    sides: cursor.map(Some),
                    changed: false,
                });
            } else if matches!(prefix, "+" | "-") {
                if next_hunk {
                    source.hunks.push(source.rows.len());
                    next_hunk = false;
                }
                let side = usize::from(prefix == "+");
                changed[side] += 1;
                source.counts[side] += 1;
            } else {
                return None;
            }
            for i in 0..2 {
                if (prefix == "+" && i == 0) || (prefix == "-" && i == 1) {
                    continue;
                }
                if cursor[i] >= expected_end[i] {
                    return None;
                }
                if cursor[i] > 0 {
                    source.text[i].push('\n');
                }
                source.text[i].push_str(value);
                cursor[i] += 1;
            }
        }
        if next_hunk || !header || cursor != expected_end {
            return None;
        }
        source.flush_changes(cursor, &mut changed);
        for (i, lf) in final_lf.into_iter().enumerate() {
            if lf && cursor[i] > 0 {
                source.text[i].push('\n');
            }
        }
        source.index_folds();
        Some(source)
    }

    fn flush_changes(&mut self, cursor: [usize; 2], changed: &mut [usize; 2]) {
        for offset in 0..changed[0].max(changed[1]) {
            self.rows.push(Row {
                sides: [0, 1]
                    .map(|i| (offset < changed[i]).then(|| cursor[i] - changed[i] + offset)),
                changed: true,
            });
        }
        *changed = [0; 2];
    }

    fn index_folds(&mut self) {
        const CONTEXT: usize = 3;
        let mut row = 0;
        while row < self.rows.len() {
            if self.rows[row].changed {
                row += 1;
                continue;
            }
            let first = row;
            while row < self.rows.len() && !self.rows[row].changed {
                row += 1;
            }
            // KIT leaves *both* boundary lines visible. Keep three lines
            // beside each change, including the fold boundary itself.
            let from = if first == 0 {
                first
            } else {
                first + CONTEXT - 1
            };
            let to = if row == self.rows.len() {
                row - 1
            } else {
                row.saturating_sub(CONTEXT)
            };
            if to > from + 3 && !self.hunks.is_empty() {
                let [Some(left), Some(right)] = self.rows[from].sides else {
                    continue;
                };
                self.folds
                    .push([left, right].map(|n| FoldRange::new(n, n + to - from)));
            }
        }
    }

    pub fn changed_lines(&self, side: usize) -> Vec<usize> {
        self.rows
            .iter()
            .filter(|row| row.changed)
            .filter_map(|row| row.sides[side])
            .collect()
    }

    /// Inline emphasis of the portion between the common prefix and suffix.
    /// Byte ranges always end on a UTF-8 boundary.
    pub fn spans(&self) -> [Vec<Range<usize>>; 2] {
        let mut spans = [Vec::new(), Vec::new()];
        let mut offsets = [0usize; 2];
        for row in &self.rows {
            let lines = [0, 1].map(|side| {
                row.sides[side].map(|_| {
                    self.text[side][offsets[side]..]
                        .split('\n')
                        .next()
                        .unwrap_or("")
                })
            });
            if let [Some(left), Some(right)] = lines
                && row.changed
            {
                let prefix = left
                    .chars()
                    .zip(right.chars())
                    .take_while(|(a, b)| a == b)
                    .map(|(c, _)| c.len_utf8())
                    .sum::<usize>();
                let suffix = left[prefix..]
                    .chars()
                    .rev()
                    .zip(right[prefix..].chars().rev())
                    .take_while(|(a, b)| a == b)
                    .map(|(c, _)| c.len_utf8())
                    .sum::<usize>();
                for (i, line) in [left, right].iter().enumerate() {
                    if prefix + suffix < line.len() {
                        spans[i].push(offsets[i] + prefix..offsets[i] + line.len() - suffix);
                    }
                }
            }
            for i in 0..2 {
                if let Some(line) = lines[i] {
                    offsets[i] += line.len() + 1;
                }
            }
        }
        spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cob_git::{FileDiff, full_context_patch};

    #[test]
    fn complete_source_preserves_gaps_aligns_insertions_and_maps_real_hunks() {
        let old = (0..100).map(|i| format!("原文 {i}\n")).collect::<String>();
        let new = old
            .replace("原文 15\n", "新增\n新文 15\n")
            .replace("原文 60\n", "")
            .replace("原文 85", "已改 85");
        let diff = FileDiff::build(
            "a.txt",
            "a.txt",
            false,
            Some(old.as_bytes()),
            Some(new.as_bytes()),
            false,
        );
        let patch = full_context_patch(&diff).unwrap();
        let source = Source::parse(&patch, [true, true]).unwrap();
        assert_eq!(source.text, [old, new]);
        assert_eq!(source.hunks.len(), diff.hunks.len());
        assert_eq!(source.hunks.len(), 3);
        assert_eq!(source.rows[16].sides, [None, Some(16)]);
        assert_eq!(source.rows[61].sides, [Some(60), None]);
        assert_eq!(source.folds.len(), 4);
        for [a, b] in &source.folds {
            assert_eq!(a.end_line - a.start_line, b.end_line - b.start_line);
        }
        for (i, spans) in source.spans().iter().enumerate() {
            for range in spans {
                assert!(source.text[i].get(range.clone()).is_some());
            }
        }
    }

    #[test]
    fn rejected_partial_context_cannot_become_editable() {
        assert!(
            Source::parse(
                "--- a/a\n+++ b/a\n@@ -12,1 +12,1 @@\n-old\n+new\n",
                [true, true]
            )
            .is_none()
        );
        assert!(
            Source::parse(
                "--- a/a\n+++ b/a\n@@ -1,1 +1,2 @@\n-old\n+new\n",
                [true, true]
            )
            .is_none()
        );
        let src = Source::parse(
            "--- /dev/null\n+++ b/a\n@@ -0,0 +1,2 @@\n+-- a\n+++ text\n",
            [false, false],
        )
        .unwrap();
        assert_eq!(src.text[1], "-- a\n++ text");
        assert_eq!(src.exists, [false, true]);
    }
}
