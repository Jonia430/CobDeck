use super::*;

use cob_gitcmd::PathPlatform;

use crate::fs_service::FilesService;
use crate::syntax::Lang;

/// Render a line split around its changed span, with the real characters
/// intact. A whitespace-only span gets a minimum width so an added or removed
/// space is still a visible block of stronger colour.
///
/// The text is coloured with the theme's `[syntax]` tokens when the diff's
/// file extension names a language the scanner knows; the inline changed span
/// keeps its background and takes the token colour of whatever it covers.
fn diff_span_text(
    theme: &theme::ThemeSnapshot,
    lang: Option<Lang>,
    text: &str,
    highlight: Option<(Range<usize>, u32)>,
    selection: Option<Range<usize>>,
    find: &[(Range<usize>, bool)],
    text_color: u32,
) -> AnyElement {
    let spans = lang.map_or_else(Vec::new, |lang| crate::syntax::scan_line(text, lang));
    let styled = |from: usize, to: usize| -> AnyElement {
        styled_piece(theme, text, from, to, &spans, selection.as_ref(), find)
    };
    let Some((range, color)) = highlight else {
        return styled(0, text.len());
    };
    let start = range.start.min(text.len());
    let end = range.end.min(text.len()).max(start);
    if start >= end {
        return styled(0, text.len());
    }
    let whitespace = text[start..end].chars().all(char::is_whitespace);
    div()
        .flex()
        .items_center()
        .whitespace_nowrap()
        .text_color(rgba(text_color))
        .when(start > 0, |this| this.child(styled(0, start)))
        .child(
            div()
                .flex_shrink_0()
                .h(crate::ui::ui_size(16.0))
                .flex()
                .items_center()
                .bg(rgba(color))
                .when(whitespace, |this| this.min_w(crate::ui::ui_size(8.0)))
                .child(styled(start, end)),
        )
        .when(end < text.len(), |this| this.child(styled(end, text.len())))
        .into_any_element()
}

/// A slice of a line as `StyledText`, with token colours and the find /
/// selection backgrounds merged into sorted, non-overlapping runs.
fn styled_piece(
    theme: &theme::ThemeSnapshot,
    text: &str,
    from: usize,
    to: usize,
    spans: &[(Range<usize>, crate::theme::SyntaxToken)],
    selection: Option<&Range<usize>>,
    find: &[(Range<usize>, bool)],
) -> AnyElement {
    let syntax = theme.syntax();
    let mut tokens = Vec::new();
    for (range, token) in spans {
        let start = range.start.max(from);
        let end = range.end.min(to);
        if start >= end {
            continue;
        }
        tokens.push((
            start - from..end - from,
            HighlightStyle {
                color: Some(Hsla::from(rgb(syntax.get(*token)))),
                ..Default::default()
            },
        ));
    }
    let mut overlays = Vec::new();
    if let Some(selected) = selection {
        let start = selected.start.max(from);
        let end = selected.end.min(to);
        if start < end {
            overlays.push((start - from..end - from, selection_highlight(theme)));
        }
    }
    for (range, current) in find {
        // The selection background wins where they overlap; skipping the whole
        // find run keeps the overlay inputs disjoint for the merge.
        if let Some(selected) = selection
            && range.start < selected.end
            && selected.start < range.end
        {
            continue;
        }
        let start = range.start.max(from);
        let end = range.end.min(to);
        // The New side paints the live working line, whose length can differ
        // from the snapshot the matches were scanned in; a stale offset that
        // is not a character boundary must not reach `StyledText`.
        if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        overlays.push((
            start - from..end - from,
            crate::find::highlight(theme, *current),
        ));
    }
    let highlights = merge_editor_highlights(tokens, overlays);
    if highlights.is_empty() {
        return text[from..to].to_string().into_any_element();
    }
    StyledText::new(text[from..to].to_string())
        .with_highlights(highlights)
        .into_any_element()
}

fn diff_cursor_text(
    theme: &theme::ThemeSnapshot,
    lang: Option<Lang>,
    text: &str,
    column: usize,
    selection: Option<Range<usize>>,
    find: &[(Range<usize>, bool)],
    color: u32,
) -> AnyElement {
    let spans = lang.map_or_else(Vec::new, |lang| crate::syntax::scan_line(text, lang));
    let caret = text
        .char_indices()
        .nth(column)
        .map(|(offset, _)| offset)
        .unwrap_or(text.len());
    div()
        .flex()
        .items_center()
        .whitespace_nowrap()
        .text_xs()
        .text_color(rgba(color))
        .child(styled_piece(
            theme,
            text,
            0,
            caret,
            &spans,
            selection.as_ref(),
            find,
        ))
        .child(
            div()
                .w(px(2.0))
                .h(crate::ui::ui_size(15.0))
                .flex_shrink_0()
                .bg(rgba(theme.accent)),
        )
        .child(styled_piece(
            theme,
            text,
            caret,
            text.len(),
            &spans,
            selection.as_ref(),
            find,
        ))
        .into_any_element()
}

/// The indent guides a diff cell paints. They live in the same scrolling
/// container as the text (so horizontal scroll moves them with it), are
/// absolute overlays (no layout, no hit testing), and use the editor's levels
/// and colour so a diff and the file read alike.
fn diff_indent_guides(
    theme: &theme::ThemeSnapshot,
    text: &str,
    char_width: f32,
    line_height: f32,
) -> Vec<AnyElement> {
    (1..=indent_guide_levels(text))
        .map(|level| {
            div()
                .absolute()
                .top_0()
                .left(px(level as f32 * 2.0 * char_width))
                .w(px(1.0))
                .h(px(line_height))
                .bg(rgba(theme.border_soft))
                .into_any_element()
        })
        .collect()
}

/// The 6px marker that shows the line break itself is inside the selection.
fn diff_newline_block(theme: &theme::ThemeSnapshot) -> AnyElement {
    div()
        .w(px(6.0))
        .h(crate::ui::ui_size(15.0))
        .flex_shrink_0()
        .bg(rgba(theme.selection()))
        .into_any_element()
}

fn diff_gutter(theme: &theme::ThemeSnapshot, line: Option<usize>, changed: bool) -> AnyElement {
    div()
        .w(crate::ui::ui_size(38.0))
        .flex_shrink_0()
        .pr_1()
        .text_right()
        .text_xs()
        .text_color(rgba(if changed {
            theme.text_secondary
        } else {
            theme.dim
        }))
        .child(line.map(|line| line.to_string()).unwrap_or_default())
        .into_any_element()
}

fn diff_cell_text(
    theme: &theme::ThemeSnapshot,
    lang: Option<Lang>,
    text: Option<&String>,
    selection: Option<Range<usize>>,
    newline_selected: bool,
    find: &[(Range<usize>, bool)],
    color: u32,
) -> AnyElement {
    let mut cell = div()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_xs()
        .text_color(rgba(color));
    if let Some(text) = text {
        let spans = lang.map_or_else(Vec::new, |lang| crate::syntax::scan_line(text, lang));
        cell = cell.child(styled_piece(
            theme,
            text,
            0,
            text.len(),
            &spans,
            selection.as_ref(),
            find,
        ));
    }
    if newline_selected {
        cell = cell.child(
            div()
                .w(px(6.0))
                .h(crate::ui::ui_size(15.0))
                .flex_shrink_0()
                .bg(rgba(theme.selection())),
        );
    }
    cell.into_any_element()
}

fn char_column_byte(text: &str, column: usize) -> usize {
    text.char_indices()
        .nth(column)
        .map(|(offset, _)| offset)
        .unwrap_or(text.len())
}

fn word_column_range(text: &str, column: usize) -> (usize, usize) {
    let byte = char_column_byte(text, column);
    let (start, end) = word_range(text, byte);
    (text[..start].chars().count(), text[..end].chars().count())
}

/// Byte range selected on one source line, or `None` when the selection does
/// not touch this side/line.
fn diff_selection_line_range(
    selection: Option<DiffTextSelection>,
    side: DiffSide,
    line: usize,
    text: &str,
) -> Option<Range<usize>> {
    let selection = selection.filter(|selection| selection.side == side)?;
    let (start, end) = selection.normalized();
    if line < start.line || line > end.line {
        return None;
    }
    let chars = text.chars().count();
    let from = if line == start.line {
        start.column.min(chars)
    } else {
        0
    };
    let to = if line == end.line {
        end.column.min(chars)
    } else {
        chars
    };
    (from < to).then(|| char_column_byte(text, from)..char_column_byte(text, to))
}

fn diff_selection_covers_newline(
    selection: Option<DiffTextSelection>,
    side: DiffSide,
    line: usize,
) -> bool {
    let Some(selection) = selection.filter(|selection| selection.side == side) else {
        return false;
    };
    let (start, end) = selection.normalized();
    start.line <= line && line < end.line
}

/// Copy just the selected text from one side. Endpoints use character columns,
/// so multibyte source text and the editor's caret offsets agree.
pub(super) fn diff_selected_text<'a>(
    selection: DiffTextSelection,
    lines: impl Iterator<Item = &'a str>,
) -> Option<String> {
    let (start, end) = selection.normalized();
    if start == end {
        return None;
    }
    let mut text = String::new();
    for (line, source) in lines
        .enumerate()
        .skip(start.line)
        .take(end.line.saturating_sub(start.line) + 1)
    {
        let chars = source.chars().count();
        let from = if line == start.line {
            start.column.min(chars)
        } else {
            0
        };
        let to = if line == end.line {
            end.column.min(chars)
        } else {
            chars
        };
        text.extend(source.chars().skip(from).take(to.saturating_sub(from)));
        if line < end.line {
            text.push('\n');
        }
    }
    (!text.is_empty()).then_some(text)
}

/// Text to copy from one diff side: the selection when it spans something,
/// otherwise the focused line. Used by both the always-read-only Old side and
/// a generated New side (staged/comparison diffs have no working buffer).
pub(super) fn diff_side_copy_text(
    selection: Option<DiffTextSelection>,
    side: DiffSide,
    lines: &[String],
) -> Option<String> {
    let selection = selection.filter(|selection| selection.side == side);
    selection
        .and_then(|selection| diff_selected_text(selection, lines.iter().map(String::as_str)))
        .or_else(|| {
            let focus = selection?.focus;
            let line = lines.get(focus.line)?;
            let end = if focus.line + 1 < lines.len() {
                DiffTextPosition::new(focus.line + 1, 0)
            } else {
                DiffTextPosition::new(focus.line, line.chars().count())
            };
            diff_selected_text(
                DiffTextSelection::new(side, DiffTextPosition::new(focus.line, 0), end),
                lines.iter().map(String::as_str),
            )
        })
}

fn diff_position_from_offset(text: &str, offset: usize) -> DiffTextPosition {
    let offset = editor_floor_char_boundary(text, offset);
    let before = &text[..offset];
    let line = before.matches('\n').count();
    let column = before
        .rsplit('\n')
        .next()
        .map(str::chars)
        .map(Iterator::count)
        .unwrap_or(0);
    DiffTextPosition::new(line, column)
}

fn diff_selection_from_file(file: &OpenFile) -> Option<DiffTextSelection> {
    let range = file.selection_range()?;
    Some(DiffTextSelection::new(
        DiffSide::New,
        diff_position_from_offset(&file.text, range.start),
        diff_position_from_offset(&file.text, range.end),
    ))
}

#[derive(Clone, Debug)]
struct DiffPointerHit {
    side: DiffSide,
    position: DiffTextPosition,
    line_text: String,
    line_count: usize,
}

/// First visible row for a positive scroll distance, plus the negative shift of
/// that row's top above the viewport — the pair [`diff_row_for_pointer`]
/// expects.
fn diff_first_visible_row(scroll_distance: f32, row_height: f32) -> (usize, f32) {
    if row_height <= 0.0 {
        return (0, 0.0);
    }
    let distance = scroll_distance.max(0.0);
    let row = (distance / row_height).floor();
    (row as usize, -(distance - row * row_height))
}

fn diff_row_for_pointer(
    pointer_y: f32,
    content_y: f32,
    row_height: f32,
    first_row: usize,
    first_row_offset: f32,
    row_count: usize,
) -> Option<usize> {
    if row_height <= 0.0 {
        return None;
    }
    // `first_row_offset` is negative by the amount the first visible row is
    // scrolled above the viewport. Subtract it to recover the offset from that
    // row's top. Starting from the list's actual top item avoids accumulating
    // drift from virtual-list row measurement and long scroll offsets.
    let row = first_row
        + (((pointer_y - content_y - first_row_offset).max(0.0)) / row_height).floor() as usize;
    (row < row_count).then_some(row)
}

fn diff_column_for_pointer(
    pointer_x: f32,
    text_x: f32,
    h_scroll: f32,
    char_width: f32,
    line_chars: usize,
) -> usize {
    if char_width <= 0.0 {
        return 0;
    }
    ((((pointer_x - text_x + h_scroll).max(0.0)) / char_width).round() as usize).min(line_chars)
}

#[allow(clippy::too_many_arguments)]
fn diff_context_row(
    theme: &theme::ThemeSnapshot,
    lang: Option<Lang>,
    old_line: usize,
    new_line: usize,
    old_text: Option<&String>,
    new_text: Option<&String>,
    row_height: f32,
    char_width: f32,
    selection: Option<DiffTextSelection>,
    cursor: Option<(usize, usize)>,
    find_old: &[(Range<usize>, bool)],
    find_new: &[(Range<usize>, bool)],
    h_scroll: f32,
) -> AnyElement {
    let old_selection = old_text
        .and_then(|text| diff_selection_line_range(selection, DiffSide::Old, old_line - 1, text));
    let new_selection = new_text
        .and_then(|text| diff_selection_line_range(selection, DiffSide::New, new_line - 1, text));
    let old_newline_selected =
        diff_selection_covers_newline(selection, DiffSide::Old, old_line - 1);
    let new_newline_selected =
        diff_selection_covers_newline(selection, DiffSide::New, new_line - 1);
    let active_cursor = cursor.filter(|(line, _)| *line == new_line);
    let new_content = match (active_cursor, new_text) {
        // The caret renderer has no newline slot of its own, so the marker is
        // appended outside it, the way the changed-row wrappers do.
        (Some((_, column)), Some(text)) => div()
            .flex()
            .items_center()
            .child(diff_cursor_text(
                theme,
                lang,
                text,
                column,
                new_selection,
                find_new,
                theme.text_secondary,
            ))
            .when(new_newline_selected, |this| {
                this.child(diff_newline_block(theme))
            })
            .into_any_element(),
        _ => diff_cell_text(
            theme,
            lang,
            new_text,
            new_selection,
            new_newline_selected,
            find_new,
            theme.text_secondary,
        ),
    };
    div()
        .flex()
        .h(px(row_height))
        .flex_shrink_0()
        .w_full()
        .child(
            div()
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .overflow_hidden()
                .child(diff_gutter(theme, Some(old_line), false))
                .child(
                    div().flex_1().min_w(px(0.0)).overflow_hidden().child(
                        div()
                            .relative()
                            .left(px(-h_scroll))
                            .whitespace_nowrap()
                            .children(diff_indent_guides(
                                theme,
                                old_text.map(String::as_str).unwrap_or(""),
                                char_width,
                                row_height,
                            ))
                            .child(diff_cell_text(
                                theme,
                                lang,
                                old_text,
                                old_selection,
                                old_newline_selected,
                                find_old,
                                theme.text_secondary,
                            )),
                    ),
                ),
        )
        .child(
            div()
                .w(crate::ui::ui_size(24.0))
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(px(1.0)).h_full().bg(rgba(theme.border_soft))),
        )
        .child(
            div()
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .overflow_hidden()
                .child(diff_gutter(theme, Some(new_line), false))
                .child(
                    div().flex_1().min_w(px(0.0)).overflow_hidden().child(
                        div()
                            .relative()
                            .left(px(-h_scroll))
                            .whitespace_nowrap()
                            .children(diff_indent_guides(
                                theme,
                                new_text.map(String::as_str).unwrap_or(""),
                                char_width,
                                row_height,
                            ))
                            .child(new_content),
                    ),
                ),
        )
        .into_any_element()
}

/// One line of the working-tree text, as `working_lines` would have split it.
///
/// `working_lines` strips one trailing newline, so the empty range an index
/// reports after the final `\n` is not a line of the file.
pub(super) fn diff_working_line<'a>(
    text: &'a str,
    lines: &EditorLineIndex,
    line: usize,
) -> Option<&'a str> {
    let index = line.checked_sub(1)?;
    let range = lines.range(index)?;
    if range.is_empty() && range.start == text.len() {
        return None;
    }
    text.get(range)
}

/// Flatten the full aligned diff. Every contiguous unchanged region gets a
/// collapse control but is visible by default, including the file's leading
/// and trailing lines.
pub(super) fn diff_list_rows(diff: &FileDiff, collapsed: &HashSet<usize>) -> Vec<DiffListRow> {
    let mut rows = Vec::with_capacity(diff.rows.len());
    let mut revert_hunks = vec![None; diff.rows.len()];
    for (hunk_index, hunk) in diff.hunks.iter().enumerate() {
        if let Some(slot) = revert_hunks.get_mut(hunk.first_change_row()) {
            *slot = Some(hunk_index);
        }
    }

    let mut row_index = 0;
    let mut gap_index = 0;
    while row_index < diff.rows.len() {
        if diff.rows[row_index].kind != DiffRowKind::Context {
            rows.push(DiffListRow::Line {
                row_index,
                revert_hunk: revert_hunks[row_index],
            });
            row_index += 1;
            continue;
        }

        let start = row_index;
        while row_index < diff.rows.len() && diff.rows[row_index].kind == DiffRowKind::Context {
            row_index += 1;
        }
        let count = row_index - start;
        rows.push(DiffListRow::GapToggle { gap_index, count });
        if !collapsed.contains(&gap_index) {
            for position in start..row_index {
                let row = &diff.rows[position];
                if let (Some(old_line), Some(new_line)) = (row.old_line, row.new_line) {
                    rows.push(DiffListRow::Context {
                        old_line: old_line - 1,
                        new_line: new_line - 1,
                    });
                }
            }
        }
        gap_index += 1;
    }
    rows
}

/// Flat index of the first changed line of `hunk_index`, mirroring
/// [`diff_list_rows`].
pub(super) fn diff_hunk_flat_index(
    diff: &FileDiff,
    collapsed: &HashSet<usize>,
    hunk_index: usize,
) -> usize {
    let Some(hunk) = diff.hunks.get(hunk_index) else {
        return diff_list_rows(diff, collapsed).len();
    };
    diff_list_rows(diff, collapsed)
        .iter()
        .position(|row| {
            matches!(
                row,
                DiffListRow::Line { row_index, .. } if *row_index == hunk.first_change_row()
            )
        })
        .unwrap_or(0)
}

/// The flat gap index a context row belongs to, or `None` for a changed row.
/// Mirrors how [`diff_list_rows`] numbers contiguous unchanged runs.
pub(super) fn diff_gap_for_row(diff: &FileDiff, row_index: usize) -> Option<usize> {
    if diff.rows.get(row_index)?.kind != DiffRowKind::Context {
        return None;
    }
    let mut gap = 0;
    let mut index = 0;
    while index < diff.rows.len() {
        if diff.rows[index].kind == DiffRowKind::Context {
            let start = index;
            while index < diff.rows.len() && diff.rows[index].kind == DiffRowKind::Context {
                index += 1;
            }
            if (start..index).contains(&row_index) {
                return Some(gap);
            }
            gap += 1;
        } else {
            index += 1;
        }
    }
    None
}

/// Flat row of `row_index` in the (possibly collapsed) list that
/// [`diff_list_rows`] builds.
pub(super) fn diff_flat_index_for_row(
    diff: &FileDiff,
    collapsed: &HashSet<usize>,
    row_index: usize,
) -> usize {
    let Some(row) = diff.rows.get(row_index) else {
        return 0;
    };
    diff_list_rows(diff, collapsed)
        .iter()
        .position(|entry| match entry {
            DiffListRow::Line {
                row_index: index, ..
            } => *index == row_index,
            DiffListRow::Context { old_line, new_line } => {
                Some(old_line + 1) == row.old_line && Some(new_line + 1) == row.new_line
            }
            DiffListRow::GapToggle { .. } => false,
        })
        .unwrap_or(0)
}

impl CobDeckApp {
    /// Find ranges for one diff side line (1-based), paired with whether each
    /// one is the current match. Empty when find is closed or the line has no
    /// match.
    fn diff_find_pairs(&self, side: DiffSide, line: Option<usize>) -> Vec<(Range<usize>, bool)> {
        let Some(line) = line else {
            return Vec::new();
        };
        if !self.find.open {
            return Vec::new();
        }
        let index = line - 1;
        let Some(ranges) = self.find.diff_lines.get(&(side, index)) else {
            return Vec::new();
        };
        let current = self
            .find
            .index
            .and_then(|current| self.find.diff_matches.get(current))
            .filter(|found| found.side == side && found.line == index)
            .map(|found| found.range.clone());
        ranges
            .iter()
            .map(|range| (range.clone(), current.as_ref() == Some(range)))
            .collect()
    }

    pub(super) fn active_diff_side(&self) -> Option<DiffSide> {
        let view = self.active_file()?.diff.as_ref()?;
        Some(view.borrow().active_side)
    }

    /// The diff side whose text exists only in the view rather than in the
    /// editor buffer: the Old side always, and the New side when the tab is
    /// read-only (staged/comparison diffs are generated and the buffer is
    /// empty). Copy and Select-All read that side's lines from the view.
    pub(super) fn generated_diff_copy_side(&self) -> Option<DiffSide> {
        let file = self.active_file()?;
        match self.active_diff_side()? {
            DiffSide::Old => Some(DiffSide::Old),
            DiffSide::New if file.read_only => Some(DiffSide::New),
            DiffSide::New => None,
        }
    }

    pub(in crate::app) fn open_diff(
        &mut self,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
        cx: &mut Context<Self>,
    ) {
        // Keep the file we are leaving in the back history; the diff view
        // itself is generated, so it never becomes a history entry.
        self.remember_position(&NavPosition {
            path: format!("diff: {path}"),
            line: 0,
            column: 0,
        });
        self.load_diff(path, orig_path, staged, None, cx);
    }

    /// Open a read-only comparison between two files. The first path is the
    /// left side and the second is the right side.
    pub(in crate::app) fn open_file_comparison(
        &mut self,
        left_path: &str,
        right_path: &str,
        cx: &mut Context<Self>,
    ) {
        self.reveal_editor_drawer();
        let ticket = self.begin_editor_open();
        let Some(service) = self.files_service() else {
            self.error = Some(
                self.tr(
                    "No file backend is available for this pane yet.",
                    "当前面板还没有可用的文件后端。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };
        let repo_root = service.root_path();
        let left_path = left_path.to_string();
        let right_path = right_path.to_string();
        cx.spawn(async move |this, cx| {
            let left = service.read_comparison_file(&left_path).resolve().await;
            let right = service.read_comparison_file(&right_path).resolve().await;
            let (left, right) = match (left, right) {
                (Ok(left), Ok(right)) => (left, right),
                (Err(error), _) => {
                    let _ = this.update(cx, |this, cx| {
                        if ticket != this.editor_open_seq {
                            return;
                        }
                        this.error = Some(format!(
                            "{}: {left_path}: {error}",
                            this.tr("Could not read file for comparison", "无法读取要对比的文件")
                        ));
                        cx.notify();
                    });
                    return;
                }
                (_, Err(error)) => {
                    let _ = this.update(cx, |this, cx| {
                        if ticket != this.editor_open_seq {
                            return;
                        }
                        this.error = Some(format!(
                            "{}: {right_path}: {error}",
                            this.tr("Could not read file for comparison", "无法读取要对比的文件")
                        ));
                        cx.notify();
                    });
                    return;
                }
            };
            let diff = FileDiff::compare(
                &right_path,
                &left_path,
                Some(&left.bytes),
                Some(&right.bytes),
                left.truncated || right.truncated,
            );
            let file = OpenFile::from_file_diff(diff, None, None, repo_root, None);
            let _ = this.update(cx, |this, cx| {
                if ticket != this.editor_open_seq {
                    return;
                }
                this.apply_loaded_diff(file, Some(ticket), cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Report a failed diff rebuild on the tab it was rebuilding. The tab is
    /// marked busy before the reload and would otherwise stay busy forever,
    /// silently ignoring every later hunk revert.
    fn fail_diff_reload(&mut self, path: &str, staged: bool, message: String) {
        let mut surfaced = false;
        for file in &self.editors {
            let Some(view) = file.diff.as_ref() else {
                continue;
            };
            let matches = {
                let borrowed = view.borrow();
                borrowed.diff.path == path
                    && borrowed.diff.staged == staged
                    && !borrowed.diff.is_comparison
            };
            if matches {
                let mut borrowed = view.borrow_mut();
                borrowed.busy = false;
                borrowed.error = Some(message.clone());
                surfaced = true;
            }
        }
        if !surfaced {
            self.git_error = Some(message);
        }
    }

    /// Open or refresh a side-by-side diff tab.
    ///
    /// A user-initiated open (no hunk to focus) activates the tab only while
    /// it is still the newest open request. A rebuild triggered by a hunk
    /// revert refreshes the tab in place and never steals focus or recreates
    /// a tab the user closed.
    pub(in crate::app) fn load_diff(
        &mut self,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
        focus_hunk: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if focus_hunk.is_none() {
            self.reveal_editor_drawer();
        }
        let ticket = focus_hunk.is_none().then(|| self.begin_editor_open());
        self.load_diff_inner(path, orig_path, staged, focus_hunk, ticket, cx);
    }

    /// Refresh a diff tab that is already on screen after a Git action. A
    /// background refresh never activates a tab or recreates one the user
    /// closed while the request was in flight.
    pub(in crate::app) fn load_diff_inner(
        &mut self,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
        focus_hunk: Option<usize>,
        ticket: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if let Some(remote) = self.remote_git.clone() {
            // Read the working side through the same service the rest of the
            // window uses; only the pane's SFTP handle keeps the save path
            // alive, so the diff does not open a second channel.
            let service = self.files_service();
            let remote_fs_for_update = service.as_ref().and_then(FilesService::remote).cloned();
            let path = path.to_string();
            let orig = orig_path.map(str::to_string);
            let (tx, rx) = async_channel::bounded(1);
            let orig_for_task = orig.clone();
            let remote_for_task = remote.clone();
            let path_for_update = path.clone();
            runtime::runtime().spawn(async move {
                let orig = orig_for_task;
                let remote = remote_for_task;
                let old_path = orig.clone().unwrap_or_else(|| path.clone());
                let old_command = match cob_gitcmd::show_file(
                    &remote.root,
                    staged.then_some("HEAD"),
                    &old_path,
                    PathPlatform::Posix,
                ) {
                    Ok(command) => command.shell(shq),
                    Err(error) => {
                        let _ = tx.send(Err(error.to_string())).await;
                        return;
                    }
                };
                let old = match remote
                    .control
                    .exec(&old_command, Duration::from_secs(15), 2 * 1024 * 1024)
                    .await
                {
                    Ok(output) => {
                        let mut truncated = output.truncated;
                        if output.timed_out || output.rejected {
                            let _ = tx.send(Err("remote git show failed".to_string())).await;
                            return;
                        }
                        let stderr = output.stderr_text();
                        let bytes = if stderr.is_empty() {
                            Some(output.stdout)
                        } else if remote_show_missing(&stderr) {
                            None
                        } else {
                            let _ = tx.send(Err(stderr)).await;
                            return;
                        };
                        if bytes
                            .as_ref()
                            .is_some_and(|bytes| bytes.len() > 2 * 1024 * 1024)
                        {
                            truncated = true;
                        }
                        (bytes, truncated)
                    }
                    Err(error) => {
                        let _ = tx.send(Err(format!("{error:#}"))).await;
                        return;
                    }
                };
                let mut working_meta = None;
                let new = if staged {
                    let new_command =
                        match cob_gitcmd::show_file(&remote.root, None, &path, PathPlatform::Posix)
                        {
                            Ok(command) => command.shell(shq),
                            Err(error) => {
                                let _ = tx.send(Err(error.to_string())).await;
                                return;
                            }
                        };
                    match remote
                        .control
                        .exec(&new_command, Duration::from_secs(15), 2 * 1024 * 1024)
                        .await
                    {
                        Ok(output) => {
                            if output.timed_out || output.rejected {
                                let _ = tx.send(Err("remote git show failed".to_string())).await;
                                return;
                            }
                            let stderr = output.stderr_text();
                            if stderr.is_empty() {
                                (Some(output.stdout), output.truncated)
                            } else if remote_show_missing(&stderr) {
                                (None, output.truncated)
                            } else {
                                let _ = tx.send(Err(stderr)).await;
                                return;
                            }
                        }
                        Err(error) => {
                            let _ = tx.send(Err(format!("{error:#}"))).await;
                            return;
                        }
                    }
                } else {
                    let service = match service {
                        Some(service) if service.is_remote() => Some(service),
                        // The active pane has no SFTP handle yet; open one on
                        // the connection the Git channel already holds.
                        _ => RemoteFs::connect(remote.control.clone(), remote.root.clone())
                            .await
                            .ok()
                            .map(FilesService::Remote),
                    };
                    match service {
                        Some(service) => match service.read_raw(&path).resolve().await {
                            Ok(file) => {
                                let truncated = file.bytes.len() > 2 * 1024 * 1024;
                                // Keep the real encoding, line ending and etag
                                // so saving the diff does not rewrite the file
                                // as UTF-8/LF or skip the conflict check.
                                working_meta = Some(RemoteWorkingMeta {
                                    encoding: file.encoding,
                                    eol: file.eol,
                                    etag: file.etag,
                                    mtime: file.mtime,
                                    size: file.size,
                                });
                                (Some(file.bytes), truncated)
                            }
                            Err(FsError::NotFound(_)) => (None, false),
                            Err(FsError::TooLarge(_)) => (None, true),
                            Err(error) => {
                                let _ = tx.send(Err(error.to_string())).await;
                                return;
                            }
                        },
                        None => (None, false),
                    }
                };
                let truncated = old.1 || new.1;
                let diff = FileDiff::build(
                    &path,
                    &orig.clone().unwrap_or_else(|| path.clone()),
                    staged,
                    old.0.as_deref(),
                    new.0.as_deref(),
                    truncated,
                );
                let _ = tx.send(Ok((diff, working_meta))).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok((diff, working_meta)) => {
                            // Keep an emptied diff open when its last revert can
                            // still be undone, so the undo action stays reachable.
                            let keep_for_undo = this
                                .diff_revert_undo
                                .as_ref()
                                .is_some_and(|undo| undo.matches(&diff.path, staged));
                            if diff.hunks.is_empty() && focus_hunk.is_some() && !keep_for_undo {
                                let path = diff.path.clone();
                                this.remove_diff_tab(&path, staged, cx);
                                return;
                            }
                            let repo_root = PathBuf::from(&remote.root);
                            let working = match (remote_fs_for_update.as_ref(), working_meta) {
                                (Some(fs), Some(meta)) => remote_diff_working(&diff, fs, meta),
                                _ => None,
                            };
                            let activated = this.apply_loaded_diff(
                                OpenFile::from_file_diff(
                                    diff,
                                    orig,
                                    Some(remote),
                                    repo_root,
                                    working,
                                ),
                                ticket,
                                cx,
                            );
                            if activated && let Some(index) = focus_hunk {
                                this.diff_focus_hunk(index, cx);
                            }
                        }
                        Err(error) => this.fail_diff_reload(&path_for_update, staged, error),
                    }
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            self.git_error = Some(self.tr("not a git repository", "不是 Git 仓库").to_string());
            cx.notify();
            return;
        };
        let repo_root = repo.root().to_path_buf();
        match repo.file_diff(path, orig_path, staged) {
            Ok(diff) => {
                // Keep an emptied diff open when its last revert can still be
                // undone, so the undo action stays reachable.
                let keep_for_undo = self
                    .diff_revert_undo
                    .as_ref()
                    .is_some_and(|undo| undo.matches(path, staged));
                if diff.hunks.is_empty() && focus_hunk.is_some() && !keep_for_undo {
                    self.remove_diff_tab(path, staged, cx);
                    return;
                }
                let working = self
                    .fs
                    .as_ref()
                    .and_then(|fs| local_diff_working(&diff, fs));
                let activated = self.apply_loaded_diff(
                    OpenFile::from_file_diff(
                        diff,
                        orig_path.map(str::to_string),
                        None,
                        repo_root,
                        working,
                    ),
                    ticket,
                    cx,
                );
                if activated && let Some(index) = focus_hunk {
                    self.diff_focus_hunk(index, cx);
                }
            }
            Err(error) => self.fail_diff_reload(path, staged, error.to_string()),
        }
        cx.notify();
    }

    pub(in crate::app) fn diff_focus_hunk(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            return;
        };
        let mut borrowed = view.borrow_mut();
        if borrowed.diff.hunks.is_empty() {
            borrowed.current_hunk = None;
            drop(borrowed);
            cx.notify();
            return;
        }
        let index = index.min(borrowed.diff.hunks.len() - 1);
        borrowed.current_hunk = Some(index);
        let flat = diff_hunk_flat_index(&borrowed.diff, &borrowed.collapsed_gaps, index);
        drop(borrowed);
        self.diff_scroll.scroll_to_item(flat, ScrollStrategy::Top);
        cx.notify();
    }

    /// Move to the next/previous changed block in the active side-by-side
    /// diff, wrapping at the ends the way VS Code's diff review does.
    pub(in crate::app) fn diff_nav(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            return;
        };
        let next = {
            let borrowed = view.borrow();
            let total = borrowed.diff.hunks.len();
            if total == 0 {
                return;
            }
            match borrowed.current_hunk {
                Some(current) if delta < 0 => {
                    if current == 0 {
                        total - 1
                    } else {
                        current - 1
                    }
                }
                Some(current) => (current + 1) % total,
                None => {
                    if delta < 0 {
                        total - 1
                    } else {
                        0
                    }
                }
            }
        };
        self.diff_focus_hunk(next, cx);
    }

    /// Stage one change block from the inline action bar, or unstage it when
    /// the tab shows the staged side. The patch comes from the `FileDiff`, so
    /// it is bound to the path and side it was built from; local and SSH
    /// workspaces share the `cob_gitcmd::apply` shape.
    pub(in crate::app) fn diff_apply_hunk(
        &mut self,
        view: &Rc<RefCell<DiffView>>,
        hunk_index: usize,
        cx: &mut Context<Self>,
    ) {
        // Locate by identity, not tab position: the tab order can change
        // between the paint and the click.
        if !self.editors.iter().any(|file| {
            file.diff
                .as_ref()
                .is_some_and(|shown| Rc::ptr_eq(shown, view))
        }) {
            return;
        }
        let view = view.clone();
        let (path, orig_path, staged, remote, repo_root, patch) = {
            let borrowed = view.borrow();
            if borrowed.busy || borrowed.diff.is_comparison {
                return;
            }
            if borrowed.diff.hunks.get(hunk_index).is_none() {
                return;
            }
            (
                borrowed.diff.path.clone(),
                borrowed.orig_path.clone(),
                borrowed.diff.staged,
                borrowed.remote.clone(),
                borrowed.repo_root.clone(),
                borrowed.diff.patch_for_hunk(hunk_index),
            )
        };
        let patch = match patch {
            Ok(patch) => patch,
            Err(error) => {
                view.borrow_mut().error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        if self.diff_path_conflicted(&path) {
            view.borrow_mut().error = Some(
                self.tr(
                    "This file has unresolved conflicts. Resolve them before staging hunks.",
                    "该文件存在未解决的冲突，请先解决冲突再暂存改动。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        {
            let mut borrowed = view.borrow_mut();
            borrowed.busy = true;
            borrowed.error = None;
        }
        cx.notify();

        // A staged diff unstages from the index; an unstaged one stages.
        let reverse = staged;
        let Some(remote) = remote else {
            self.run_local_git_job(
                move || {
                    let repo = GitRepo::new(&repo_root).map_err(|error| error.to_string())?;
                    repo.apply_index_hunk_patch(&patch, reverse)
                        .map_err(|error| error.to_string())
                },
                move |this, result, cx| match result {
                    Ok(()) => {
                        this.refresh_git(cx);
                        this.load_diff(&path, orig_path.as_deref(), staged, Some(hunk_index), cx);
                    }
                    Err(error) => {
                        let message = this.diff_revert_error(&error);
                        let mut borrowed = view.borrow_mut();
                        borrowed.busy = false;
                        borrowed.error = Some(message);
                    }
                },
                cx,
            );
            return;
        };

        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let command = cob_gitcmd::apply(&remote.root, true, reverse).shell(shq);
            let result = remote
                .control
                .exec_with_stdin(
                    &command,
                    patch.as_bytes(),
                    Duration::from_secs(20),
                    64 * 1024,
                )
                .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let outcome = match result {
                Ok(output)
                    if !output.timed_out
                        && output.stderr.is_empty()
                        && output.exit_status.unwrap_or(0) == 0 =>
                {
                    Ok(())
                }
                Ok(output) => Err(if output.stderr.is_empty() {
                    "remote git apply failed".to_string()
                } else {
                    output.stderr_text()
                }),
                Err(error) => Err(format!("{error:#}")),
            };
            let _ = this.update(cx, |this, cx| match outcome {
                Ok(()) => {
                    this.refresh_git(cx);
                    this.load_diff(&path, orig_path.as_deref(), staged, Some(hunk_index), cx);
                }
                Err(error) => {
                    let message = this.diff_revert_error(&error);
                    let mut borrowed = view.borrow_mut();
                    borrowed.busy = false;
                    borrowed.error = Some(message);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Whether `git status` reports unresolved conflicts for `path`. Rewriting
    /// hunks of a conflicted file would mangle the conflict markers, so the
    /// diff view asks the user to resolve them first.
    fn diff_path_conflicted(&self, path: &str) -> bool {
        self.git_status.as_ref().is_some_and(|status| {
            status
                .files
                .iter()
                .any(|file| file.path == path && file.kind == "conflict")
        })
    }

    /// Turn a raw `git apply` failure into something the diff banner can show.
    /// A patch that no longer applies almost always means the file changed
    /// after the diff was built, so the actionable advice is to reload.
    fn diff_revert_error(&self, error: &str) -> String {
        let lower = error.to_lowercase();
        if lower.contains("does not apply")
            || lower.contains("patch failed")
            || lower.contains("does not match index")
            || lower.contains("corrupt patch")
        {
            self.tr(
                "The change no longer applies; reload the diff and try again.",
                "改动已无法应用，请重新加载 diff 后再试。",
            )
            .to_string()
        } else {
            error.to_string()
        }
    }

    fn remember_diff_revert(
        &mut self,
        path: &str,
        staged: bool,
        patch: Option<String>,
        remote: Option<RemoteGit>,
    ) {
        self.diff_revert_undo = patch.map(|patch| DiffRevertUndo {
            path: path.to_string(),
            staged,
            patch,
            remote,
        });
    }

    /// Undo the last hunk revert by applying its patch forward to the same
    /// side the revert ran against.
    pub(in crate::app) fn diff_undo_revert(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            return;
        };
        if view.borrow().diff.is_comparison {
            return;
        }
        let (path, orig_path, staged, repo_root) = {
            let borrowed = view.borrow();
            (
                borrowed.diff.path.clone(),
                borrowed.orig_path.clone(),
                borrowed.diff.staged,
                borrowed.repo_root.clone(),
            )
        };
        let Some(undo) = self.diff_revert_undo.take() else {
            return;
        };
        if !undo.matches(&path, staged) || view.borrow().busy {
            self.diff_revert_undo = Some(undo);
            return;
        }
        {
            let mut borrowed = view.borrow_mut();
            borrowed.busy = true;
            borrowed.error = None;
        }
        cx.notify();

        let patch = undo.patch.clone();
        let Some(remote) = undo.remote else {
            // Same repository the diff tab records, not whichever workspace
            // happens to be active now.
            let patch = patch.clone();
            self.run_local_git_job(
                move || {
                    let repo = GitRepo::new(&repo_root).map_err(|error| error.to_string())?;
                    if staged {
                        repo.apply_index_patch(&patch)
                    } else {
                        repo.apply_worktree_patch(&patch)
                    }
                    .map_err(|error| error.to_string())
                },
                move |this, result, cx| match result {
                    Ok(()) => {
                        this.refresh_git(cx);
                        this.load_diff(&path, orig_path.as_deref(), staged, None, cx);
                    }
                    Err(error) => {
                        let message = this.diff_revert_error(&error);
                        let mut borrowed = view.borrow_mut();
                        borrowed.busy = false;
                        borrowed.error = Some(message);
                    }
                },
                cx,
            );
            return;
        };

        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let command = cob_gitcmd::apply(&remote.root, staged, false).shell(shq);
            let result = remote
                .control
                .exec_with_stdin(
                    &command,
                    patch.as_bytes(),
                    Duration::from_secs(20),
                    64 * 1024,
                )
                .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let outcome = match result {
                Ok(output)
                    if !output.timed_out
                        && output.stderr.is_empty()
                        && output.exit_status.unwrap_or(0) == 0 =>
                {
                    Ok(())
                }
                Ok(output) => Err(if output.stderr.is_empty() {
                    "remote git apply failed".to_string()
                } else {
                    output.stderr_text()
                }),
                Err(error) => Err(format!("{error:#}")),
            };
            let _ = this.update(cx, |this, cx| match outcome {
                Ok(()) => {
                    this.refresh_git(cx);
                    this.load_diff(&path, orig_path.as_deref(), staged, None, cx);
                }
                Err(error) => {
                    let message = this.diff_revert_error(&error);
                    let mut borrowed = view.borrow_mut();
                    borrowed.busy = false;
                    borrowed.error = Some(message);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Rebuild the active diff tab. The diff banner offers this after a failed
    /// apply so a stale view does not keep rejecting hunks.
    pub(in crate::app) fn diff_reload_active(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            return;
        };
        let (path, orig_path, staged, focus) = {
            let borrowed = view.borrow();
            (
                borrowed.diff.path.clone(),
                borrowed.orig_path.clone(),
                borrowed.diff.staged,
                borrowed.current_hunk,
            )
        };
        {
            let mut borrowed = view.borrow_mut();
            borrowed.busy = false;
            borrowed.error = None;
        }
        self.load_diff(&path, orig_path.as_deref(), staged, focus, cx);
    }

    /// Revert exactly one changed block, either in the working tree or in the
    /// index for a staged diff.
    ///
    /// The tab is located by the `DiffView` the click was painted from, not by
    /// its position in `editors`: the tab order can change between rendering
    /// and the click, and reverting through a stale index would edit another
    /// file's hunk.
    pub(in crate::app) fn diff_revert_hunk(
        &mut self,
        view: &Rc<RefCell<DiffView>>,
        hunk_index: usize,
        cx: &mut Context<Self>,
    ) {
        if !self.editors.iter().any(|file| {
            file.diff
                .as_ref()
                .is_some_and(|shown| Rc::ptr_eq(shown, view))
        }) {
            return;
        }
        let view = view.clone();
        let (path, orig_path, staged, remote, repo_root, diff) = {
            let borrowed = view.borrow();
            if borrowed.busy {
                return;
            }
            if borrowed.diff.hunks.get(hunk_index).is_none() {
                return;
            }
            (
                borrowed.diff.path.clone(),
                borrowed.orig_path.clone(),
                borrowed.diff.staged,
                borrowed.remote.clone(),
                borrowed.repo_root.clone(),
                borrowed.diff.clone(),
            )
        };
        if self.diff_path_conflicted(&path) {
            let mut borrowed = view.borrow_mut();
            borrowed.busy = false;
            borrowed.error = Some(
                self.tr(
                    "This file has unresolved conflicts. Resolve them before discarding hunks.",
                    "该文件存在未解决的冲突，请先解决冲突再丢弃改动。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        // Capture the forward patch before reverting: applying it again is the
        // undo for both the index and the working-tree paths.
        let undo_patch = view.borrow().diff.patch_for_hunk(hunk_index).ok();
        {
            let mut borrowed = view.borrow_mut();
            borrowed.busy = true;
            borrowed.error = None;
        }
        cx.notify();

        let Some(remote) = remote else {
            // Use the repository this tab was opened from. `self.git` follows
            // the active workspace and may point at another repo after a
            // workspace switch; applying the hunk there would modify the wrong
            // file.
            self.run_local_git_job(
                move || {
                    let repo = GitRepo::new(&repo_root).map_err(|error| error.to_string())?;
                    if staged {
                        repo.revert_index_hunk(&diff, hunk_index)
                    } else {
                        repo.revert_worktree_hunk(&diff, hunk_index)
                    }
                    .map_err(|error| error.to_string())
                },
                move |this, result, cx| match result {
                    Ok(()) => {
                        this.remember_diff_revert(&path, staged, undo_patch, None);
                        this.refresh_git(cx);
                        this.load_diff(&path, orig_path.as_deref(), staged, Some(hunk_index), cx);
                    }
                    Err(error) => {
                        let message = this.diff_revert_error(&error);
                        let mut borrowed = view.borrow_mut();
                        borrowed.busy = false;
                        borrowed.error = Some(message);
                    }
                },
                cx,
            );
            return;
        };

        if staged {
            let patch = match view.borrow().diff.patch_for_hunk(hunk_index) {
                Ok(patch) => patch,
                Err(error) => {
                    let mut borrowed = view.borrow_mut();
                    borrowed.busy = false;
                    borrowed.error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            };
            let undo_remote = remote.clone();
            let undo_patch_for_undo = undo_patch.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let command = cob_gitcmd::apply(&remote.root, true, true).shell(shq);
                let result = remote
                    .control
                    .exec_with_stdin(
                        &command,
                        patch.as_bytes(),
                        Duration::from_secs(20),
                        64 * 1024,
                    )
                    .await;
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let outcome = match result {
                    Ok(output)
                        if !output.timed_out
                            && output.stderr.is_empty()
                            && output.exit_status.unwrap_or(0) == 0 =>
                    {
                        Ok(())
                    }
                    Ok(output) => Err(if output.stderr.is_empty() {
                        "remote git apply failed".to_string()
                    } else {
                        output.stderr_text()
                    }),
                    Err(error) => Err(format!("{error:#}")),
                };
                let _ = this.update(cx, |this, cx| match outcome {
                    Ok(()) => {
                        this.remember_diff_revert(
                            &path,
                            staged,
                            undo_patch_for_undo,
                            Some(undo_remote),
                        );
                        this.refresh_git(cx);
                        this.load_diff(&path, orig_path.as_deref(), staged, Some(hunk_index), cx);
                    }
                    Err(error) => {
                        let message = this.diff_revert_error(&error);
                        let mut borrowed = view.borrow_mut();
                        borrowed.busy = false;
                        borrowed.error = Some(message);
                        cx.notify();
                    }
                });
            })
            .detach();
            return;
        }

        let (bytes, delete) = match view.borrow().diff.reverted_worktree_bytes(hunk_index) {
            Ok(result) => result,
            Err(error) => {
                let mut borrowed = view.borrow_mut();
                borrowed.busy = false;
                borrowed.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let Some(fs) = self.workspace_remote() else {
            let mut borrowed = view.borrow_mut();
            borrowed.busy = false;
            borrowed.error = Some(
                self.tr(
                    "remote workspace is no longer connected",
                    "远程工作区已断开连接",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };
        let expected = view.borrow().diff.clone();
        let path_for_task = path.clone();
        let undo_remote = remote.clone();
        let undo_patch_for_undo = undo_patch.clone();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = async {
                if expected.new_exists {
                    let current = fs
                        .read_file(&path_for_task)
                        .await
                        .map_err(|error| error.to_string())?;
                    if !expected.worktree_matches(&current.bytes) {
                        return Err(
                            "file changed on disk since the diff was loaded; reopen it".to_string()
                        );
                    }
                } else {
                    match fs.read_file(&path_for_task).await {
                        Ok(_) => {
                            return Err(
                                "file changed on disk since the diff was loaded; reopen it"
                                    .to_string(),
                            );
                        }
                        Err(RemoteFsError::NotFound(_)) => {}
                        Err(error) => return Err(error.to_string()),
                    }
                }
                if delete {
                    fs.delete_file(&path_for_task)
                        .await
                        .map_err(|error| error.to_string())
                } else {
                    fs.write_file(&path_for_task, &bytes)
                        .await
                        .map_err(|error| error.to_string())
                }
            }
            .await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => {
                    this.remember_diff_revert(
                        &path,
                        staged,
                        undo_patch_for_undo,
                        Some(undo_remote),
                    );
                    this.refresh_git(cx);
                    this.load_diff(&path, orig_path.as_deref(), staged, Some(hunk_index), cx);
                }
                Err(error) => {
                    let message = this.diff_revert_error(&error);
                    let mut borrowed = view.borrow_mut();
                    borrowed.busy = false;
                    borrowed.error = Some(message);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(in crate::app) fn open_commit(
        &mut self,
        hash: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let valid = hash == "HEAD"
            || (hash.len() >= 4
                && hash.len() <= 40
                && hash.chars().all(|ch| ch.is_ascii_hexdigit()));
        if !valid {
            self.git_error = Some(self.tr("invalid commit id", "无效的提交 ID").to_string());
            cx.notify();
            return;
        }
        self.remember_position(&NavPosition {
            path: format!("commit: {hash}"),
            line: 0,
            column: 0,
        });
        let ticket = self.begin_editor_open();
        if let Some(remote) = self.remote_git.clone() {
            let command = match cob_gitcmd::show_commit(&remote.root, &hash) {
                Ok(command) => command.shell(shq),
                Err(error) => {
                    self.git_error = Some(error.to_string());
                    cx.notify();
                    return;
                }
            };
            let label = format!("commit {hash}");
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = remote
                    .control
                    .exec(&command, Duration::from_secs(15), 2 * 1024 * 1024)
                    .await;
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(output) => {
                            if ticket == this.editor_open_seq {
                                let binary = output.stdout.iter().any(|byte| *byte == 0);
                                let text = output.stdout_text();
                                this.set_active_file(
                                    OpenFile::from_diff(
                                        &label,
                                        GitDiff {
                                            path: label.clone(),
                                            staged: false,
                                            text,
                                            binary,
                                            truncated: output.truncated,
                                        },
                                    ),
                                    false,
                                    cx,
                                );
                                this.focus_editor_pending = true;
                            }
                        }
                        Err(error) => this.git_error = Some(format!("{error:#}")),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            return;
        };
        match repo.show(&hash) {
            Ok(text) => {
                let label = format!("commit {hash}");
                self.set_active_file(
                    OpenFile::from_diff(
                        &label,
                        GitDiff {
                            path: label.clone(),
                            staged: false,
                            text,
                            binary: false,
                            truncated: false,
                        },
                    ),
                    false,
                    cx,
                );
                self.focus_editor_pending = true;
            }
            Err(error) => self.git_error = Some(error.to_string()),
        }
        cx.notify();
    }

    /// Open a read-only unified diff of one stash entry, the same way the
    /// commit history renders `git show`.
    pub(in crate::app) fn open_stash(&mut self, commit: String, cx: &mut Context<Self>) {
        self.remember_position(&NavPosition {
            path: format!("stash: {commit}"),
            line: 0,
            column: 0,
        });
        let ticket = self.begin_editor_open();
        let stash = self.git_stashes.iter().find(|stash| stash.commit == commit);
        let index = stash.map(|stash| stash.index).unwrap_or(0);
        let name = stash.map(|stash| stash.name.clone()).unwrap_or_default();
        let label = if name.is_empty() {
            format!("stash@{{{index}}}")
        } else {
            format!("stash@{{{index}}}: {name}")
        };
        if let Some(remote) = self.remote_git.clone() {
            let command = cob_gitcmd::stash_show(&remote.root, &commit, true).shell(shq);
            let fallback = cob_gitcmd::stash_show(&remote.root, &commit, false).shell(shq);
            let label_for_task = label.clone();
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let mut result = remote
                    .control
                    .exec(&command, Duration::from_secs(15), 2 * 1024 * 1024)
                    .await;
                // Git older than 2.32 rejects --include-untracked.
                let needs_fallback = match &result {
                    Ok(output) => {
                        !output.stderr.is_empty()
                            && (output.stderr_text().contains("unknown option")
                                || output.stderr_text().contains("usage:"))
                    }
                    Err(_) => false,
                };
                if needs_fallback {
                    result = remote
                        .control
                        .exec(&fallback, Duration::from_secs(15), 2 * 1024 * 1024)
                        .await;
                }
                let _ = tx.send(result).await;
            });
            cx.spawn(async move |this, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(output) => {
                            if ticket == this.editor_open_seq {
                                let binary = output.stdout.iter().any(|byte| *byte == 0);
                                let text = output.stdout_text();
                                this.set_active_file(
                                    OpenFile::from_diff(
                                        &label_for_task,
                                        GitDiff {
                                            path: label_for_task.clone(),
                                            staged: false,
                                            text,
                                            binary,
                                            truncated: output.truncated,
                                        },
                                    ),
                                    false,
                                    cx,
                                );
                                this.focus_editor_pending = true;
                            }
                        }
                        Err(error) => this.git_error = Some(format!("{error:#}")),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        let Some(repo) = self.git.as_ref() else {
            self.git_error = Some(self.tr("not a git repository", "不是 Git 仓库").to_string());
            cx.notify();
            return;
        };
        match repo.stash_diff(&commit) {
            Ok(text) => {
                let binary = text.as_bytes().contains(&0);
                self.set_active_file(
                    OpenFile::from_diff(
                        &label,
                        GitDiff {
                            path: label.clone(),
                            staged: false,
                            text,
                            binary,
                            truncated: false,
                        },
                    ),
                    false,
                    cx,
                );
                self.focus_editor_pending = true;
            }
            Err(error) => self.git_error = Some(error.to_string()),
        }
        cx.notify();
    }

    /// Recompute side-by-side rows after the editable right side changed. The
    /// text is already visible; this only updates hunk alignment and colours.
    pub(in crate::app) fn refresh_diff_models(&mut self, cx: &mut Context<Self>) {
        for file in &mut self.editors {
            let Some(view) = file.diff.as_ref() else {
                continue;
            };
            if file.read_only {
                continue;
            }
            let text = file.text.clone();
            let mut borrowed = view.borrow_mut();
            if borrowed.working_text == text {
                continue;
            }
            borrowed.working_text = text.clone();
            borrowed.diff.update_working_text(&text);
            borrowed.max_columns = diff_max_columns(&borrowed.diff);
            borrowed.collapsed_gaps.clear();
            borrowed.rows_revision = borrowed.rows_revision.wrapping_add(1);
            borrowed.current_hunk = if borrowed.diff.hunks.is_empty() {
                None
            } else {
                Some(
                    borrowed
                        .current_hunk
                        .unwrap_or(0)
                        .min(borrowed.diff.hunks.len() - 1),
                )
            };
        }
        cx.notify();
    }

    /// Header for the side-by-side diff tab: file identity, change navigation,
    /// per-file discard, fullscreen and close.
    fn diff_side_labels(&self, diff: &FileDiff) -> (String, String) {
        let old_label = if diff.is_comparison {
            diff.old_path.clone()
        } else if diff.old_exists {
            if diff.staged {
                self.tr("HEAD", "HEAD").to_string()
            } else {
                self.tr("Index", "暂存区").to_string()
            }
        } else {
            self.tr("(empty)", "（空）").to_string()
        };
        let new_label = if diff.is_comparison {
            diff.path.clone()
        } else if diff.new_exists {
            if diff.staged {
                self.tr("Index", "暂存区").to_string()
            } else {
                self.tr("Working tree", "工作区").to_string()
            }
        } else {
            self.tr("(deleted)", "（已删除）").to_string()
        };
        (old_label, new_label)
    }

    /// Flattened rows for this particular diff view, rebuilt only when its
    /// alignment or collapsed gaps change.
    fn diff_rows(&self, view: &Rc<RefCell<DiffView>>) -> Rc<Vec<DiffListRow>> {
        let borrowed = view.borrow();
        let revision = borrowed.rows_revision;
        if let Some((cached_view, cached_revision, rows)) = self.diff_rows_cache.borrow().as_ref()
            && Rc::ptr_eq(cached_view, view)
            && *cached_revision == revision
        {
            return rows.clone();
        }
        let rows = Rc::new(diff_list_rows(&borrowed.diff, &borrowed.collapsed_gaps));
        *self.diff_rows_cache.borrow_mut() = Some((view.clone(), revision, rows.clone()));
        rows
    }

    /// Whether a diff tab offers the per-block stage/unstage bar. A comparison
    /// diff has no index to write, and a conflicted file would get its conflict
    /// markers merged into the patch.
    fn diff_shows_hunk_actions(&self, diff: &FileDiff) -> bool {
        !diff.is_comparison && !diff.hunks.is_empty() && !self.diff_path_conflicted(&diff.path)
    }

    pub(in crate::app) fn render_diff_header(
        &self,
        file: &OpenFile,
        view: &Rc<RefCell<DiffView>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let borrowed = view.borrow();
        let diff = &borrowed.diff;
        let total = diff.hunks.len();
        let current = borrowed.current_hunk.map(|index| index + 1).unwrap_or(0);
        let busy = borrowed.busy;
        let error = borrowed.error.clone();
        let staged = diff.staged;
        let (old_label, new_label) = self.diff_side_labels(diff);
        let stats = format!("+{} −{}", diff.additions, diff.deletions);
        let busy_label = busy.then(|| self.tr("applying…", "正在应用…"));

        div()
            .flex()
            .flex_col()
            .min_w(px(0.0))
            .overflow_hidden()
            .border_b_1()
            .border_color(rgba(self.theme.border))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(diff.is_comparison, |this| this.child(div().flex_1()))
                    .when(!diff.is_comparison, |this| {
                        this.child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .overflow_hidden()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .whitespace_nowrap()
                                        .text_sm()
                                        .text_color(rgba(self.theme.text))
                                        .child(diff.path.clone()),
                                )
                                .child(
                                    div()
                                        .whitespace_nowrap()
                                        .text_xs()
                                        .text_color(rgba(self.theme.muted))
                                        .child(format!("{old_label} → {new_label} · {stats}")),
                                ),
                        )
                    })
                    .when(busy_label.is_some(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgba(self.theme.accent))
                                .child(busy_label.unwrap_or_default()),
                        )
                    })
                    .when(total > 0, |this| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    kit::icon_button(
                                        div()
                                            .id("diff-prev")
                                            .px_1()
                                            .rounded(px(self.theme.metrics().radius_sm))
                                            .text_xs()
                                            .text_color(rgba(self.theme.muted)),
                                        &self.theme,
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.diff_nav(-1, cx);
                                    }))
                                    .child("↑"),
                                )
                                .child(
                                    div()
                                        .w(px(52.0))
                                        .text_center()
                                        .text_xs()
                                        .text_color(rgba(self.theme.text_secondary))
                                        .child(format!("{current} / {total}")),
                                )
                                .child(
                                    kit::icon_button(
                                        div()
                                            .id("diff-next")
                                            .px_1()
                                            .rounded(px(self.theme.metrics().radius_sm))
                                            .text_xs()
                                            .text_color(rgba(self.theme.muted)),
                                        &self.theme,
                                    )
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.diff_nav(1, cx);
                                    }))
                                    .child("↓"),
                                ),
                        )
                    })
                    .when(
                        !diff.is_comparison
                            && self
                                .diff_revert_undo
                                .as_ref()
                                .is_some_and(|undo| undo.matches(&diff.path, staged)),
                        |this| {
                            this.child(
                                kit::button(
                                    div().id("diff-undo-revert"),
                                    &self.theme,
                                    kit::ButtonKind::Accent,
                                    kit::ButtonSize::Compact,
                                )
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.diff_undo_revert(cx);
                                }))
                                .child(self.tr("Undo revert", "撤销还原")),
                            )
                        },
                    )
                    .child(
                        kit::button(
                            div().id("diff-fullscreen"),
                            &self.theme,
                            kit::ButtonKind::Accent,
                            kit::ButtonSize::Compact,
                        )
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.editor_fullscreen = !this.editor_fullscreen;
                            this.focus_editor_pending = true;
                            cx.notify();
                        }))
                        .child(if self.editor_fullscreen {
                            self.tr("Restore", "还原")
                        } else {
                            self.tr("Fullscreen", "全屏")
                        }),
                    )
                    .child(
                        kit::text_action(
                            div()
                                .id("diff-close")
                                .px_1()
                                .text_xs()
                                .text_color(rgba(self.theme.muted)),
                            &self.theme,
                            kit::ActionTone::Inherit,
                        )
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.close_open_file(cx);
                        }))
                        .child("×"),
                    ),
            )
            .when(error.is_some(), |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .flex()
                        .items_center()
                        .gap_2()
                        .bg(rgba(self.theme.danger_bg))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_xs()
                                .text_color(rgba(self.theme.danger_text))
                                .child(error.clone().unwrap_or_default()),
                        )
                        .child(
                            kit::text_action(
                                div().id("diff-reload").text_xs(),
                                &self.theme,
                                kit::ActionTone::Accent,
                            )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.diff_reload_active(cx);
                            }))
                            .child(self.tr("Reload", "重新加载")),
                        ),
                )
            })
            .when(file.error.is_some(), |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgba(self.theme.danger_text))
                        .bg(rgba(self.theme.danger_bg))
                        .child(file.error.clone().unwrap_or_default()),
                )
            })
            .when(file.conflict.is_some(), |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgba(self.theme.warn))
                        .bg(rgba(self.theme.warn_bg))
                        .child(self.tr(
                            "file changed on disk; saving is paused",
                            "文件已在磁盘上变化，保存已暂停",
                        )),
                )
            })
            .into_any_element()
    }

    /// Side-by-side body: a column header plus a scroll area whose direct
    /// children are diff rows and one collapsible child per unchanged gap.
    pub(in crate::app) fn render_diff_body(
        &self,
        view: &Rc<RefCell<DiffView>>,
        file: &OpenFile,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let borrowed = view.borrow();
        let diff = &borrowed.diff;
        let editable = !file.read_only && !file.binary && !file.truncated;
        // Computed once per frame: the lane marks are the same for every row,
        // and `diff_path_conflicted` walks the whole status list.
        let stage_actions = self.diff_shows_hunk_actions(diff);
        let (old_label, new_label) = self.diff_side_labels(diff);

        if diff.binary {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgba(self.theme.muted))
                .child(self.tr(
                    "binary or non-UTF-8 file; no side-by-side diff",
                    "二进制或非 UTF-8 文件，无法并排对比",
                ))
                .into_any_element();
        }
        if diff.truncated {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgba(self.theme.warn))
                .child(self.tr(
                    "file is too large for a side-by-side diff",
                    "文件过大，无法并排对比",
                ))
                .into_any_element();
        }
        if diff.hunks.is_empty() {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgba(self.theme.muted))
                .child(self.tr("no textual changes", "没有文本更改"))
                .into_any_element();
        }

        let column_header = div()
            .flex()
            .h(px(22.0))
            .flex_shrink_0()
            .items_center()
            .border_b_1()
            .border_color(rgba(self.theme.border))
            .bg(rgba(self.theme.panel_alt))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(old_label),
                    )
                    .when(diff.is_comparison, |this| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .text_color(rgba(self.theme.danger))
                                .child(format!("−{}", diff.deletions)),
                        )
                    }),
            )
            .child(div().w(crate::ui::ui_size(24.0)).flex_shrink_0())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(new_label),
                    )
                    .when(diff.is_comparison, |this| {
                        this.child(
                            div().flex_shrink_0().flex().items_center().gap_2().child(
                                div()
                                    .text_color(rgba(self.theme.success_text))
                                    .child(format!("+{}", diff.additions)),
                            ),
                        )
                    }),
            );

        // Flattening walks every diff row and pushes one line per file line, so
        // the list is reused until the diff or the collapsed regions change.
        let rows = self.diff_rows(view);
        let overview_marks = self.diff_overview_marks(&rows, diff);
        drop(borrowed);
        let row_count = rows.len();
        let overview_scrollbar = self.render_editor_scrollbar(
            EditorScrollbarTarget::Diff,
            EditorScrollbarAxis::Vertical,
            overview_marks,
            cx,
        );
        let horizontal_scrollbar = self.render_editor_scrollbar(
            EditorScrollbarTarget::Diff,
            EditorScrollbarAxis::Horizontal,
            Vec::new(),
            cx,
        );
        let view_for_rows = view.clone();
        let processor = cx.processor(move |this, range: Range<usize>, _window, cx| {
            let mut items = Vec::with_capacity(range.len());
            let Some(file) = this.active_file() else {
                return items;
            };
            // Cached per buffer version: splitting the whole file again for
            // every painted slice was O(file lines) per frame.
            let lines = this.editor_line_index(file);
            let working = (file.text.as_str(), lines.as_ref());
            let borrowed = view_for_rows.borrow();
            let view_selection = borrowed.selection;
            let active_side = borrowed.active_side;
            drop(borrowed);
            // On the editable side the live buffer owns the selection: every
            // edit and arrow key clears `selection_anchor`, and the view's copy
            // is not updated with it, so falling back to `view_selection` would
            // repaint a stale drag range. Read-only sides have no buffer to
            // draw from and use the view's own selection.
            let selection = if editable && active_side == DiffSide::New {
                diff_selection_from_file(file)
            } else {
                view_selection
            };
            // The diff caret is shown for the active tab even while the OS
            // window focus is on another pane; clicking a right-side row sets
            // it.
            let cursor = if active_side != DiffSide::New {
                None
            } else if editable {
                // The live buffer owns the editable caret.
                let (line, column) = file.cursor_line_column();
                Some((line + 1, column))
            } else {
                // A read-only side has no caret of its own; only a click's
                // zero-length selection places one.
                view_selection
                    .filter(|selection| selection.side == DiffSide::New)
                    .map(|selection| (selection.focus.line + 1, selection.focus.column))
            };
            for index in range {
                if let Some(entry) = rows.get(index) {
                    items.push(this.render_diff_list_row(
                        &view_for_rows,
                        *entry,
                        working,
                        cursor,
                        editable,
                        stage_actions,
                        selection,
                        cx,
                    ));
                }
            }
            items
        });

        div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(column_header)
            .child(
                div()
                    .id("diff-scroll")
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .track_focus(&self.editor_focus)
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::diff_mouse_down))
                    .on_mouse_move(cx.listener(Self::diff_mouse_drag))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::diff_mouse_up))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(Self::diff_mouse_up))
                    .on_key_down(cx.listener(Self::editor_key))
                    .on_scroll(cx.listener(Self::diff_horizontal_mouse_wheel))
                    .cursor(CursorStyle::IBeam)
                    .font(crate::fonts::code_font(self.terminal_font.clone()))
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .child(
                                uniform_list("diff-rows", row_count, processor)
                                    .size_full()
                                    .track_scroll(&self.diff_scroll),
                            )
                            .child(overview_scrollbar)
                            .child(horizontal_scrollbar),
                    ),
            )
            .into_any_element()
    }

    fn diff_pointer_hit(
        &self,
        view: &Rc<RefCell<DiffView>>,
        pointer: Point<Pixels>,
    ) -> Option<DiffPointerHit> {
        let rows = self.diff_rows(view);
        // `logical_scroll_top` derives its row from `child_bounds`, which a
        // `UniformListScrollHandle` never fills, so it always reports row 0.
        // The list's pixel offset plus the uniform row height is the source of
        // truth (the same shape `editor_mouse_down` uses).
        let (bounds, offset) = {
            let scroll = self.diff_scroll.0.borrow();
            (scroll.base_handle.bounds(), scroll.base_handle.offset())
        };
        let (first_row, first_row_offset) =
            diff_first_visible_row(-f32::from(offset.y), self.editor_line_height);
        let row = diff_row_for_pointer(
            f32::from(pointer.y),
            f32::from(bounds.origin.y),
            self.editor_line_height,
            first_row,
            first_row_offset,
            rows.len(),
        )?;
        let (old_line, new_line) = match rows.get(row)? {
            DiffListRow::Context { old_line, new_line } => (Some(*old_line), Some(*new_line)),
            DiffListRow::Line { row_index, .. } => {
                let borrowed = view.borrow();
                let row = borrowed.diff.rows.get(*row_index)?;
                (
                    row.old_line.map(|line| line - 1),
                    row.new_line.map(|line| line - 1),
                )
            }
            DiffListRow::GapToggle { .. } => return None,
        };

        let width = f32::from(bounds.size.width);
        let split = 24.0 * self.ui_scale();
        let gutter = 38.0 * self.ui_scale();
        let half = ((width - split) * 0.5).max(0.0);
        let split_x = f32::from(bounds.origin.x) + half;
        // The centre gutter/revert button is not part of either text column.
        if (f32::from(pointer.x) - split_x - split * 0.5).abs() < split * 0.5 {
            return None;
        }
        let side = if f32::from(pointer.x) < split_x {
            DiffSide::Old
        } else {
            DiffSide::New
        };
        let line = match side {
            DiffSide::Old => old_line?,
            DiffSide::New => new_line?,
        };
        let borrowed = view.borrow();
        let (line_text, line_count, h_scroll) = match side {
            DiffSide::Old => (
                borrowed.diff.old_lines.get(line).cloned()?,
                borrowed.diff.old_lines.len(),
                borrowed.h_scroll,
            ),
            DiffSide::New => {
                let file = self.active_file()?;
                let (line_text, line_count) = if !file.text.is_empty() || !file.read_only {
                    (
                        file.text.split('\n').nth(line).unwrap_or("").to_string(),
                        file.text.split('\n').count(),
                    )
                } else {
                    (
                        borrowed.diff.new_lines.get(line).cloned()?,
                        borrowed.diff.new_lines.len(),
                    )
                };
                (line_text, line_count, borrowed.h_scroll)
            }
        };
        drop(borrowed);
        let text_x = match side {
            DiffSide::Old => f32::from(bounds.origin.x) + gutter,
            DiffSide::New => f32::from(bounds.origin.x) + half + split + gutter,
        };
        let line_chars = line_text.chars().count();
        let column = diff_column_for_pointer(
            f32::from(pointer.x),
            text_x,
            h_scroll,
            self.editor_char_width,
            line_chars,
        );
        Some(DiffPointerHit {
            side,
            position: DiffTextPosition::new(line, column),
            line_text,
            line_count,
        })
    }

    fn diff_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.editor_focus, cx);
        self.focus_editor_pending = false;
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            return;
        };
        let Some(hit) = self.diff_pointer_hit(&view, event.position) else {
            return;
        };
        let shift = event.modifiers.shift;
        // An editable New side belongs to the buffer. After typing or an arrow
        // key the view's copy is stale (its anchor is not cleared with the
        // buffer's), so a shift-click extends from the live range instead.
        let previous = match self.active_file() {
            Some(file)
                if hit.side == DiffSide::New
                    && !file.read_only
                    && !file.binary
                    && !file.truncated =>
            {
                diff_selection_from_file(file)
            }
            _ => view
                .borrow()
                .selection
                .filter(|selection| selection.side == hit.side),
        };
        let previous_anchor = previous.map(|selection| selection.anchor).or_else(|| {
            (hit.side == DiffSide::New)
                .then(|| {
                    self.active_file().and_then(|file| {
                        file.selection_anchor
                            .map(|offset| diff_position_from_offset(&file.text, offset))
                    })
                })
                .flatten()
        });
        let line_chars = hit.line_text.chars().count();
        let (anchor, focus) = if event.click_count >= 3 {
            let end = if hit.position.line + 1 < hit.line_count {
                DiffTextPosition::new(hit.position.line + 1, 0)
            } else {
                DiffTextPosition::new(hit.position.line, line_chars)
            };
            (DiffTextPosition::new(hit.position.line, 0), end)
        } else if event.click_count >= 2 {
            let (start, end) = word_column_range(&hit.line_text, hit.position.column);
            (
                DiffTextPosition::new(hit.position.line, start),
                DiffTextPosition::new(hit.position.line, end),
            )
        } else {
            (
                if shift {
                    previous_anchor.unwrap_or(hit.position)
                } else {
                    hit.position
                },
                hit.position,
            )
        };
        let selection = DiffTextSelection::new(hit.side, anchor, focus);
        {
            let mut borrowed = view.borrow_mut();
            borrowed.active_side = hit.side;
            borrowed.selecting = true;
            borrowed.selection = Some(selection);
        }
        if hit.side == DiffSide::Old {
            if let Some(file) = self.active_file_mut() {
                file.selection_anchor = None;
            }
        } else if let Some(file) = self.active_file_mut()
            && !file.read_only
            && !file.binary
            && !file.truncated
        {
            file.selection_anchor =
                Some(line_column_offset(&file.text, anchor.line, anchor.column));
            file.cursor = line_column_offset(&file.text, focus.line, focus.column);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn diff_mouse_drag(
        &mut self,
        event: &gpui::MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            return;
        };
        let Some(selection) = view.borrow().selection else {
            return;
        };
        if !view.borrow().selecting {
            return;
        }
        let Some(hit) = self.diff_pointer_hit(&view, event.position) else {
            return;
        };
        if hit.side != selection.side {
            return;
        }
        let updated = DiffTextSelection::new(selection.side, selection.anchor, hit.position);
        view.borrow_mut().selection = Some(updated);
        if updated.side == DiffSide::New
            && let Some(file) = self.active_file_mut()
            && !file.read_only
            && !file.binary
            && !file.truncated
        {
            file.cursor = line_column_offset(&file.text, hit.position.line, hit.position.column);
        }
        cx.notify();
    }

    fn diff_mouse_up(
        &mut self,
        _event: &gpui::MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            return;
        };
        let mut borrowed = view.borrow_mut();
        borrowed.selecting = false;
        // Keep even a zero-length New selection: on a read-only side it is the
        // only persistent caret position. It paints nothing, but without it a
        // click would fall back to the buffer's default offset 0.
        let clear_file_anchor = borrowed.selection.is_none_or(DiffTextSelection::is_empty)
            && borrowed.active_side == DiffSide::New;
        drop(borrowed);
        if clear_file_anchor
            && let Some(file) = self.active_file_mut()
            && file.selection_anchor == Some(file.cursor)
        {
            file.selection_anchor = None;
        }
        cx.notify();
    }

    /// Render one flattened diff row without building the rest of the list.
    fn render_diff_list_row(
        &self,
        view: &Rc<RefCell<DiffView>>,
        entry: DiffListRow,
        working: (&str, &EditorLineIndex),
        cursor: Option<(usize, usize)>,
        editable: bool,
        stage_actions: bool,
        selection: Option<DiffTextSelection>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match entry {
            DiffListRow::GapToggle { gap_index, count } => {
                let expanded = !view.borrow().collapsed_gaps.contains(&gap_index);
                self.render_diff_gap_toggle(view, gap_index, count, expanded, cx)
            }
            DiffListRow::Context { old_line, new_line } => {
                let find_old = self.diff_find_pairs(DiffSide::Old, Some(old_line + 1));
                let find_new = self.diff_find_pairs(DiffSide::New, Some(new_line + 1));
                let borrowed = view.borrow();
                diff_context_row(
                    &self.theme,
                    Lang::from_path(&borrowed.diff.path),
                    old_line + 1,
                    new_line + 1,
                    borrowed.diff.old_lines.get(old_line),
                    borrowed.diff.new_lines.get(new_line),
                    self.editor_line_height,
                    self.editor_char_width,
                    selection,
                    cursor,
                    &find_old,
                    &find_new,
                    borrowed.h_scroll,
                )
            }
            DiffListRow::Line {
                row_index,
                revert_hunk,
            } => {
                let borrowed = view.borrow();
                let row = &borrowed.diff.rows[row_index];
                self.render_diff_row(
                    view,
                    row,
                    revert_hunk,
                    working,
                    cursor,
                    editable,
                    stage_actions,
                    selection,
                    cx,
                )
            }
        }
    }

    /// One 18px "N unchanged lines" bar. Expanded context lines are separate
    /// flattened rows, so this row keeps the list height uniform.
    fn render_diff_gap_toggle(
        &self,
        view: &Rc<RefCell<DiffView>>,
        gap_index: usize,
        count: usize,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let gap_view = view.clone();
        let label = if expanded {
            format!("⌃ {count} {}", self.tr("unchanged lines", "行未更改"))
        } else {
            format!("⋯ {count} {}", self.tr("unchanged lines", "行未更改"))
        };
        kit::toolbar_button(div(), &self.theme)
            .id(SharedString::from(format!("diff-gap-toggle-{gap_index}")))
            .h(px(self.editor_line_height))
            .flex_shrink_0()
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .bg(rgba(self.theme.panel_alt))
            .text_xs()
            .text_color(rgba(self.theme.muted))
            .on_click(cx.listener(move |_this, _event, _window, cx| {
                let mut borrowed = gap_view.borrow_mut();
                if !borrowed.collapsed_gaps.remove(&gap_index) {
                    borrowed.collapsed_gaps.insert(gap_index);
                }
                borrowed.rows_revision = borrowed.rows_revision.wrapping_add(1);
                drop(borrowed);
                cx.notify();
            }))
            .child(label)
            .into_any_element()
    }

    /// One small square action in the diff's centre lane. `height` is the full
    /// row when it is the only action, or half of it when it sits under
    /// another.
    #[allow(clippy::too_many_arguments)]
    fn diff_lane_action(
        &self,
        view: &Rc<RefCell<DiffView>>,
        hunk_index: usize,
        label: &'static str,
        id_prefix: &'static str,
        tone: kit::ActionTone,
        color: u32,
        height: Option<f32>,
        apply: fn(&mut Self, &Rc<RefCell<DiffView>>, usize, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let action_view = view.clone();
        let el = kit::text_action(div(), &self.theme, tone)
            .id(SharedString::from(format!(
                "{id_prefix}-{:p}-{hunk_index}",
                Rc::as_ptr(view)
            )))
            .w(crate::ui::ui_size(24.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(rgba(color))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                cx.stop_propagation();
                apply(this, &action_view, hunk_index, cx);
            }));
        let el = match height {
            Some(height) => el.h(px(height)),
            None => el.h_full(),
        };
        el.child(label).into_any_element()
    }

    pub(in crate::app) fn render_diff_row(
        &self,
        view: &Rc<RefCell<DiffView>>,
        row: &DiffRow,
        revert_hunk: Option<usize>,
        working: (&str, &EditorLineIndex),
        cursor: Option<(usize, usize)>,
        editable: bool,
        stage_actions: bool,
        selection: Option<DiffTextSelection>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let removed = matches!(row.kind, DiffRowKind::Removed | DiffRowKind::Modified);
        let added = matches!(row.kind, DiffRowKind::Added | DiffRowKind::Modified);
        let left_color = if removed {
            self.theme.danger_text
        } else {
            self.theme.text_secondary
        };
        let right_color = if added {
            self.theme.success_text
        } else {
            self.theme.text_secondary
        };
        let left_bg = removed.then(|| self.theme.diff_removed_bg);
        let right_bg = added.then(|| self.theme.diff_added_bg);
        let left_text = row.old_text.as_deref().unwrap_or("");
        // The right side is the live working-tree file, not a snapshot from the
        // last diff, so typing appears immediately.
        let right_text = row
            .new_line
            .and_then(|line| diff_working_line(working.0, working.1, line))
            .unwrap_or_else(|| row.new_text.as_deref().unwrap_or(""));
        // VS Code-style inline diff: the line keeps its light added/removed
        // tint, and only the changed span (including a single space) gets the
        // stronger shade.
        let (left_highlight, right_highlight) = if row.kind == DiffRowKind::Modified {
            let (old_range, new_range) = changed_char_ranges(left_text, right_text);
            let left =
                (!old_range.is_empty()).then(|| (old_range, self.theme.diff_removed_highlight_bg));
            let right =
                (!new_range.is_empty()).then(|| (new_range, self.theme.diff_added_highlight_bg));
            (left, right)
        } else {
            (None, None)
        };
        let lang = Lang::from_path(&view.borrow().diff.path);
        let left_selection = row.old_line.and_then(|line| {
            diff_selection_line_range(selection, DiffSide::Old, line - 1, left_text)
        });
        let right_selection = row.new_line.and_then(|line| {
            diff_selection_line_range(selection, DiffSide::New, line - 1, right_text)
        });
        let left_newline_selected = row
            .old_line
            .is_some_and(|line| diff_selection_covers_newline(selection, DiffSide::Old, line - 1));
        let right_newline_selected = row
            .new_line
            .is_some_and(|line| diff_selection_covers_newline(selection, DiffSide::New, line - 1));
        let find_left = self.diff_find_pairs(DiffSide::Old, row.old_line);
        let find_right = self.diff_find_pairs(DiffSide::New, row.new_line);
        let left_content = diff_span_text(
            &self.theme,
            lang,
            left_text,
            left_highlight,
            left_selection,
            &find_left,
            left_color,
        );
        let active_cursor = cursor.filter(|(line, _)| row.new_line == Some(*line));
        let right_content = if let Some((_, column)) = active_cursor {
            diff_cursor_text(
                &self.theme,
                lang,
                right_text,
                column,
                right_selection,
                &find_right,
                right_color,
            )
        } else {
            diff_span_text(
                &self.theme,
                lang,
                right_text,
                right_highlight,
                right_selection,
                &find_right,
                right_color,
            )
        };
        // Both halves share one horizontal offset so a long line stays aligned
        // side by side. The gutter never moves.
        let h_scroll = view.borrow().h_scroll;

        let left = div()
            .flex()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_hidden()
            .when_some(left_bg, |this, color| this.bg(rgba(color)))
            .child(diff_gutter(&self.theme, row.old_line, removed))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgba(left_color))
                    .child(
                        div()
                            .relative()
                            .left(px(-h_scroll))
                            .whitespace_nowrap()
                            .children(diff_indent_guides(
                                &self.theme,
                                left_text,
                                self.editor_char_width,
                                self.editor_line_height,
                            ))
                            .child(div().flex().items_center().child(left_content).when(
                                left_newline_selected,
                                |this| {
                                    this.child(
                                        div()
                                            .w(px(6.0))
                                            .h(crate::ui::ui_size(15.0))
                                            .flex_shrink_0()
                                            .bg(rgba(self.theme.selection())),
                                    )
                                },
                            )),
                    ),
            );
        let right = div()
            .flex()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_hidden()
            .when_some(right_bg, |this, color| this.bg(rgba(color)))
            .child(diff_gutter(&self.theme, row.new_line, added))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgba(right_color))
                    .child(
                        div()
                            .relative()
                            .left(px(-h_scroll))
                            .whitespace_nowrap()
                            .children(diff_indent_guides(
                                &self.theme,
                                right_text,
                                self.editor_char_width,
                                self.editor_line_height,
                            ))
                            .child(div().flex().items_center().child(right_content).when(
                                right_newline_selected,
                                |this| {
                                    this.child(
                                        div()
                                            .w(px(6.0))
                                            .h(crate::ui::ui_size(15.0))
                                            .flex_shrink_0()
                                            .bg(rgba(self.theme.selection())),
                                    )
                                },
                            )),
                    ),
            );

        // The centre lane carries the per-hunk actions: the revert arrow and,
        // stacked under it, the stage/unstage mark for the same block.
        let stage_hunk = revert_hunk.filter(|_| stage_actions);
        let revert_index = editable.then_some(revert_hunk).flatten();
        let staged = view.borrow().diff.staged;
        let stacked = revert_index.is_some() && stage_hunk.is_some();
        let lane_height = stacked.then(|| self.editor_line_height / 2.0);
        let mut lane_children: Vec<AnyElement> = Vec::new();
        if let Some(hunk_index) = revert_index {
            lane_children.push(self.diff_lane_action(
                view,
                hunk_index,
                "→",
                "diff-revert",
                kit::ActionTone::InheritDanger,
                self.theme.accent,
                lane_height,
                Self::diff_revert_hunk,
                cx,
            ));
        }
        if let Some(hunk_index) = stage_hunk {
            let (label, tone, color) = if staged {
                ("−", kit::ActionTone::Muted, self.theme.muted)
            } else {
                ("+", kit::ActionTone::Accent, self.theme.accent)
            };
            lane_children.push(self.diff_lane_action(
                view,
                hunk_index,
                label,
                "diff-stage",
                tone,
                color,
                lane_height,
                Self::diff_apply_hunk,
                cx,
            ));
        }
        let middle = if lane_children.is_empty() {
            div()
                .w(crate::ui::ui_size(24.0))
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(px(1.0)).h_full().bg(rgba(self.theme.border_soft)))
                .into_any_element()
        } else {
            div()
                .w(crate::ui::ui_size(24.0))
                .h_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .children(lane_children)
                .into_any_element()
        };

        div()
            .flex()
            .h(px(self.editor_line_height))
            .flex_shrink_0()
            .w_full()
            .child(left)
            .child(middle)
            .child(right)
            .into_any_element()
    }

    /// Apply a diff that finished loading asynchronously.
    ///
    /// Returns whether the tab ended up active. A tab that is still open is
    /// refreshed in place, so a background rebuild neither steals the active
    /// tab nor drops content. A tab that no longer exists is created only when
    /// this is still the newest open request; otherwise the result is stale
    /// and is discarded.
    fn apply_loaded_diff(
        &mut self,
        file: OpenFile,
        ticket: Option<u64>,
        cx: &mut Context<Self>,
    ) -> bool {
        let identity = file.diff.as_ref().map(|view| {
            let borrowed = view.borrow();
            (
                borrowed.diff.path.clone(),
                borrowed.diff.staged,
                borrowed.diff.is_comparison,
                borrowed.diff.old_path.clone(),
            )
        });
        let Some((path, staged, is_comparison, old_path)) = identity else {
            // Generated views (commit/stash) are handled by their callers.
            return false;
        };
        let current = ticket.is_some_and(|ticket| ticket == self.editor_open_seq);
        let existing = self.editors.iter().position(|editor| {
            editor.diff.as_ref().is_some_and(|view| {
                let borrowed = view.borrow();
                borrowed.diff.path == path
                    && borrowed.diff.staged == staged
                    && borrowed.diff.is_comparison == is_comparison
                    && (!is_comparison || borrowed.diff.old_path == old_path)
            })
        });
        match existing {
            Some(index) => {
                // A dirty diff buffer is never discarded by a background
                // rebuild. An explicit open still focuses the tab, matching
                // `set_active_file`.
                if !may_replace_editor(&self.editors[index], &file) {
                    if current {
                        self.active_editor = index;
                        self.focus_editor_pending = true;
                    }
                    return current || index == self.active_editor;
                }
                self.editors[index] = file;
                let active = current || index == self.active_editor;
                if active {
                    self.active_editor = index;
                    self.focus_editor_pending = true;
                }
                *self.editor_lines_cache.borrow_mut() = None;
                if active {
                    self.diff_scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
                self.refresh_quick_diff(cx);
                active
            }
            None if current => {
                self.set_active_file(file, false, cx);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_pointer_row_accounts_for_the_virtual_list_scroll() {
        assert_eq!(
            diff_row_for_pointer(130.0, 100.0, 10.0, 5, -20.0, 20),
            Some(10)
        );
        assert_eq!(diff_row_for_pointer(80.0, 100.0, 10.0, 0, 0.0, 8), Some(0));
        assert_eq!(diff_row_for_pointer(190.0, 100.0, 10.0, 0, 0.0, 8), None);
    }

    #[test]
    fn diff_first_visible_row_comes_from_the_pixel_offset() {
        // A whole row of scroll: the first visible row is row 5, flush with the
        // viewport top.
        assert_eq!(diff_first_visible_row(50.0, 10.0), (5, 0.0));
        // Partially scrolled: row 5 sits 3px above the viewport.
        assert_eq!(diff_first_visible_row(53.0, 10.0), (5, -3.0));
        // No scroll (and a defensive negative), plus a zero row height.
        assert_eq!(diff_first_visible_row(0.0, 10.0), (0, 0.0));
        assert_eq!(diff_first_visible_row(-4.0, 10.0), (0, 0.0));
        assert_eq!(diff_first_visible_row(20.0, 0.0), (0, 0.0));
    }

    #[test]
    fn diff_pointer_row_matches_the_pixel_offset_pair() {
        // Pointer 17px into a list scrolled 53px: row 5 is 3px above the top,
        // so the hit is row 7.
        let (first_row, first_offset) = diff_first_visible_row(53.0, 10.0);
        assert_eq!(
            diff_row_for_pointer(117.0, 100.0, 10.0, first_row, first_offset, 40),
            Some(7)
        );
    }

    #[test]
    fn diff_pointer_column_includes_horizontal_scroll_and_clamps() {
        assert_eq!(diff_column_for_pointer(120.0, 100.0, 10.0, 10.0, 12), 3);
        assert_eq!(diff_column_for_pointer(400.0, 100.0, 0.0, 10.0, 12), 12);
        assert_eq!(diff_column_for_pointer(40.0, 100.0, 0.0, 10.0, 12), 0);
    }

    #[test]
    fn diff_gap_and_flat_row_follow_the_flattened_list() {
        let diff = FileDiff::build(
            "a.txt",
            "a.txt",
            false,
            Some(b"one\ntwo\nthree\nfour\n".as_slice()),
            Some(b"one\nTHREE\nthree\nfour\n".as_slice()),
            false,
        );
        // Row 0 is context (`one`), row 1 changed (`two` / `THREE`), rows 2-3
        // are context again (`four` with the trailing empty line).
        assert_eq!(diff.rows[1].kind, DiffRowKind::Modified);
        assert_eq!(diff_gap_for_row(&diff, 0), Some(0));
        assert_eq!(diff_gap_for_row(&diff, 1), None);
        let flat = diff_flat_index_for_row(&diff, &HashSet::new(), 1);
        assert!(matches!(
            diff_list_rows(&diff, &HashSet::new())[flat],
            DiffListRow::Line {
                row_index: 1,
                revert_hunk: Some(0),
            }
        ));
        // Collapsing the leading gap removes its context rows; the changed row
        // keeps a valid flat index.
        let mut collapsed = HashSet::new();
        collapsed.insert(0);
        let flat = diff_flat_index_for_row(&diff, &collapsed, 1);
        assert!(matches!(
            diff_list_rows(&diff, &collapsed)[flat],
            DiffListRow::Line { row_index: 1, .. }
        ));
    }
}
