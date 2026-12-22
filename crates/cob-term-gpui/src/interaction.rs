//! Pointer-interaction helpers shared by the 0.x desktop and the 1.0 shell.
//!
//! These are pure functions over an immutable [`Frame`] plus the small
//! scrollbar-state machine, so selection text, link hit testing and scrollbar
//! geometry cannot drift between the two shells. Painting and session writes
//! stay with each application.

use std::sync::LazyLock;

use cob_term_core::{Frame, SearchMatch};
use regex::Regex;

use crate::renderer::Selection;

static LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s<>()\[\]{}"']+"#).expect("url regex"));

/// Shortest thumb, as a fraction of the terminal height, so a very long
/// scrollback still leaves something to grab.
pub const MIN_SCROLLBAR_THUMB: f32 = 0.06;

/// Visibility state for a custom-painted scrollbar.
///
/// GPUI has no common scrollbar base for the terminal and the virtualized
/// editor lists, so both embed this state machine. Keeping the visibility rule
/// here prevents their hover, drag and activity behavior from drifting apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollbarBase {
    hovered: bool,
    dragging: bool,
    /// The represented axis changed recently. The owner schedules the timer
    /// that clears this flag so a wheel gesture does not hide the thumb before
    /// the user can read its position.
    active: bool,
}

impl ScrollbarBase {
    pub fn is_visible(self) -> bool {
        self.hovered || self.dragging || self.active
    }

    pub fn set_hovered(&mut self, hovered: bool) -> bool {
        if self.hovered == hovered {
            return false;
        }
        self.hovered = hovered;
        true
    }

    pub fn set_dragging(&mut self, dragging: bool) -> bool {
        if self.dragging == dragging {
            return false;
        }
        self.dragging = dragging;
        true
    }

    pub fn set_active(&mut self, active: bool) -> bool {
        if self.active == active {
            return false;
        }
        self.active = active;
        true
    }
}

/// Whether `x` is inside the scrollbar's hover/click band of a pane whose
/// right edge is `right`. The band is `width` pixels wide; the thumb is painted
/// exactly that wide while hovered or dragged, so the visible target and the
/// click target agree. The band stops at the pane edge: a lower bound alone
/// kept the thumb widened after the pointer crossed into the neighbouring
/// pane.
pub fn scrollbar_hit(x: f32, right: f32, width: f32) -> bool {
    x >= right - width && x <= right
}

/// `(top, height)` of the scrollback thumb, both as fractions of the terminal
/// height. `display_offset` counts lines scrolled up from the live screen.
pub fn scrollbar_thumb(
    history_size: usize,
    display_offset: usize,
    rows: u16,
) -> Option<(f32, f32)> {
    if history_size == 0 || rows == 0 {
        return None;
    }
    let total = (history_size + rows as usize) as f32;
    let height = (rows as f32 / total).clamp(MIN_SCROLLBAR_THUMB, 1.0);
    let scrolled = history_size.saturating_sub(display_offset) as f32 / history_size as f32;
    Some(((1.0 - height) * scrolled, height))
}

/// Display offset for a pointer on the scrollbar track. `grab` is the
/// pointer's offset inside the thumb, in pixels; the thumb's top follows the
/// pointer minus `grab`, clamped to the track.
pub fn scrollbar_offset(
    pointer_y: f32,
    track_top: f32,
    track_height: f32,
    thumb_height: f32,
    grab: f32,
    history: usize,
) -> usize {
    if history == 0 {
        return 0;
    }
    let travel = track_height - thumb_height;
    if travel <= 0.0 {
        return 0;
    }
    let thumb_top = (pointer_y - track_top - grab).clamp(0.0, travel);
    let fraction = thumb_top / travel;
    ((history as f32 * (1.0 - fraction)).round() as usize).min(history)
}

/// The URL under `(row, col)`, if any.
///
/// An explicit OSC 8 span wins over guessing a URL from the text: the visible
/// label need not look like a URL at all.
pub fn link_at(frame: &Frame, row: usize, col: usize) -> Option<String> {
    if let Some(uri) = frame.hyperlink(row, col) {
        return Some(uri.to_string());
    }
    let text = frame.row_text(row);
    for found in LINK_RE.find_iter(&text) {
        let start = text[..found.start()].chars().count();
        let end = text[..found.end()].chars().count();
        if col >= start && col < end {
            return Some(
                found
                    .as_str()
                    .trim_end_matches(['.', ',', ';', ':', ')', ']', '}'])
                    .to_string(),
            );
        }
    }
    None
}

/// Whether a selection covers more than the single cell placed on mouse-down.
/// A drag that starts and ends on the same cell must not overwrite the
/// clipboard.
pub fn selection_spans_text(selection: Selection) -> bool {
    let selection = selection.normalized();
    selection.start != selection.end
}

/// The text a copy-on-select drag should place on the clipboard, or `None`
/// when the drag did not select anything worth copying (no selection, a single
/// cell, or only cell padding).
pub fn copyable_selection_text(frame: &Frame, selection: Option<Selection>) -> Option<String> {
    let selection = selection?;
    if !selection_spans_text(selection) {
        return None;
    }
    let text = selected_text(frame, selection)?;
    (!text.is_empty()).then_some(text)
}

/// Whether a selection can contribute clipboard text.
///
/// The frame only carries the visible viewport; a selection that extends into
/// scrollback is resolved by the session actor, so geometry beyond the viewport
/// counts as text even when the visible cells are blank.
pub fn selection_has_text(frame: &Frame, selection: Option<Selection>) -> bool {
    let Some(selection) = selection else {
        return false;
    };
    if !selection_spans_text(selection) {
        return false;
    }
    if copyable_selection_text(frame, Some(selection)).is_some() {
        return true;
    }
    if frame.rows == 0 {
        return false;
    }
    let visible = selection
        .to_viewport(frame.display_offset, frame.history_size)
        .normalized();
    visible.start.0 < 0 || visible.end.0 >= frame.rows as isize
}

/// The text a selection covers in the current viewport.
///
/// The anchor can be partly or wholly outside the current viewport; only cells
/// the frame can still read contribute. Rows joined by a terminal soft-wrap
/// stay on one logical line; only an actual newline starts a new line. Trailing
/// padding is trimmed at each logical-line end so copying does not append the
/// grid's blank columns.
pub fn selected_text(frame: &Frame, selection: Selection) -> Option<String> {
    if frame.rows == 0 {
        return None;
    }
    let selection = selection
        .to_viewport(frame.display_offset, frame.history_size)
        .normalized();
    let first_row = selection.start.0.max(0);
    let last_row = selection.end.0.min(frame.rows as isize - 1);
    if first_row > last_row {
        return None;
    }
    let mut text = String::new();
    for row in first_row..=last_row {
        let frame_row = row as usize;
        let start = if row == selection.start.0 {
            selection.start.1
        } else {
            0
        };
        let end = if row == selection.end.0 {
            selection.end.1
        } else {
            frame.cols.saturating_sub(1) as usize
        };
        let mut line = String::new();
        for col in start..=end {
            if let Some(cell) = frame.cell(frame_row, col) {
                line.push_str(&cell.text());
            }
        }
        let wraps_to_next = frame.row_wraps(frame_row);
        if wraps_to_next {
            text.push_str(&line);
        } else {
            text.push_str(line.trim_end());
        }
        if row < last_row && !wraps_to_next {
            text.push('\n');
        }
    }
    (!text.is_empty()).then_some(text)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CellClass {
    Blank,
    Word,
    Punctuation,
}

fn cell_class(frame: &Frame, row: usize, col: usize) -> CellClass {
    // A spacer is the right half of a wide glyph; classify it as that glyph.
    let mut col = col;
    while col > 0 && frame.cell(row, col).is_some_and(|cell| cell.spacer) {
        col -= 1;
    }
    let Some(cell) = frame.cell(row, col) else {
        return CellClass::Blank;
    };
    let text = cell.text();
    if text.is_empty() {
        return if cell.zero.is_empty() {
            CellClass::Blank
        } else {
            CellClass::Word
        };
    }
    if text.chars().all(char::is_whitespace) {
        CellClass::Blank
    } else if text
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '/' | '\\' | '.' | '-' | '~' | '+'))
    {
        CellClass::Word
    } else {
        CellClass::Punctuation
    }
}

fn quote_bounds(frame: &Frame, row: usize, col: usize) -> Option<(usize, usize)> {
    let clicked = frame.cell(row, col)?.text();
    if clicked == "'" || clicked == "\"" {
        let quote = clicked.as_str();
        if let Some(end) = ((col + 1)..frame.cols as usize).find(|&cursor| {
            frame
                .cell(row, cursor)
                .is_some_and(|cell| cell.text() == quote)
        }) {
            return (col + 1 < end).then_some((col + 1, end - 1));
        }
        if let Some(start) = (0..col).rev().find(|&cursor| {
            frame
                .cell(row, cursor)
                .is_some_and(|cell| cell.text() == quote)
        }) {
            return (start + 1 < col).then_some((start + 1, col - 1));
        }
    }
    for quote in ["'", "\""] {
        let start = (0..col).rev().find(|&cursor| {
            frame
                .cell(row, cursor)
                .is_some_and(|cell| cell.text() == quote)
        });
        let end = ((col + 1)..frame.cols as usize).find(|&cursor| {
            frame
                .cell(row, cursor)
                .is_some_and(|cell| cell.text() == quote)
        });
        if let (Some(start), Some(end)) = (start, end)
            && start < col
            && col < end
        {
            return Some((start + 1, end - 1));
        }
    }
    None
}

/// Inclusive column range of the word or punctuation run around `col`.
///
/// Double-click uses this; a wide glyph's spacer resolves to the glyph's
/// class, so clicking either half selects the same word. Path symbols
/// (`/ . _ - ~ + \`) stay inside a word; whitespace is the ordinary delimiter.
pub fn word_bounds(frame: &Frame, row: usize, col: usize) -> Option<(usize, usize)> {
    if row >= frame.rows as usize || col >= frame.cols as usize {
        return None;
    }
    if let Some(bounds) = quote_bounds(frame, row, col) {
        return Some(bounds);
    }
    let class = cell_class(frame, row, col);
    let cols = frame.cols as usize;
    let mut start = col;
    while start > 0 && cell_class(frame, row, start - 1) == class {
        start -= 1;
    }
    let mut end = col;
    while end + 1 < cols && cell_class(frame, row, end + 1) == class {
        end += 1;
    }
    Some((start, end))
}

/// Inclusive viewport bounds of the logical line containing `row`.
///
/// Triple-click uses this so a line that soft-wraps across several visual rows
/// is selected as one line.
pub fn logical_line_bounds(frame: &Frame, row: usize) -> Option<((usize, usize), (usize, usize))> {
    if row >= frame.rows as usize || frame.cols == 0 {
        return None;
    }
    let mut first = row;
    while first > 0 && frame.row_wraps(first - 1) {
        first -= 1;
    }
    let mut last = row;
    while last + 1 < frame.rows as usize && frame.row_wraps(last) {
        last += 1;
    }
    Some(((first, 0), (last, frame.cols as usize - 1)))
}

/// Scrollback-stable selection produced by a terminal click gesture.
///
/// One click selects a cell, two select a word/punctuation run, and three or
/// more select the complete logical line across soft wraps.
pub fn selection_for_click(
    frame: &Frame,
    row: usize,
    col: usize,
    click_count: usize,
    display_offset: usize,
    history_size: usize,
) -> Option<Selection> {
    let (start, end) = match click_count {
        0 | 1 => ((row, col), (row, col)),
        2 => {
            let (start, end) = word_bounds(frame, row, col)?;
            ((row, start), (row, end))
        }
        _ => logical_line_bounds(frame, row)?,
    };
    Some(Selection {
        start: (
            Selection::viewport_row(start.0, display_offset, history_size),
            start.1,
        ),
        end: (
            Selection::viewport_row(end.0, display_offset, history_size),
            end.1,
        ),
    })
}

/// Scrollback-stable selection for a match at the given display offset, or
/// `None` when the match is entirely outside the painted viewport.
///
/// The Ghostty backend reports matches that span a soft-wrapped row boundary;
/// such a match covers every row it touches, clamped to the viewport.
pub fn selection_for_match(frame: &Frame, hit: SearchMatch, offset: usize) -> Option<Selection> {
    let rows = frame.rows as usize;
    let cols = frame.cols as usize;
    if rows == 0 || cols == 0 {
        return None;
    }
    let history = frame.history_size as isize;
    let start_row = hit.line as isize + history;
    let end_row = hit.end_line.max(hit.line) as isize + history;
    let visible_start = history - offset as isize;
    let visible_end = visible_start + rows as isize - 1;
    if end_row < visible_start || start_row > visible_end {
        return None;
    }
    let start = if start_row < visible_start {
        (visible_start, 0)
    } else {
        (start_row, hit.start_col.min(cols - 1))
    };
    let end = if end_row > visible_end {
        (visible_end, cols - 1)
    } else {
        (end_row, hit.end_col.min(cols - 1))
    };
    Some(Selection { start, end })
}

/// Display offset that makes a match visible. A line already in view keeps the
/// current offset (no surprise jump); a history line gets a third of the
/// viewport as context above it.
pub fn match_scroll_offset(frame: &Frame, hit: SearchMatch) -> usize {
    let rows = frame.rows as i32;
    let row = hit.line + frame.display_offset as i32;
    if row >= 0 && row < rows {
        return frame.display_offset;
    }
    if hit.line >= 0 {
        return 0;
    }
    ((-hit.line - rows.max(1) / 3).max(0) as usize).min(frame.history_size)
}

/// One arrow-key move per typed character. `right_half` places the caret after
/// the clicked character instead of before it, which is what makes clicking
/// the right side of a glyph feel like a text editor.
///
/// Only the cursor row is editable this way: clicks on output belong to text
/// selection, and the pane refuses to edit while a full-screen or
/// mouse-reporting program owns the terminal.
pub fn caret_move(
    frame: &Frame,
    row: usize,
    col: usize,
    right_half: bool,
) -> Option<(bool, usize)> {
    if frame.modes.mouse_reporting() || frame.modes.alternate_screen || frame.display_offset != 0 {
        return None;
    }
    if !frame.cursor.visible || row != frame.cursor.row as usize || col >= frame.cols as usize {
        return None;
    }
    let boundary = (col + usize::from(right_half)).min(row_content_end(frame, row));
    let target = char_index(frame, row, boundary);
    let current = char_index(frame, row, frame.cursor.col as usize);
    match target.cmp(&current) {
        std::cmp::Ordering::Greater => Some((true, target - current)),
        std::cmp::Ordering::Less => Some((false, current - target)),
        std::cmp::Ordering::Equal => None,
    }
}

/// One past the last non-blank cell of a row, but never before the cursor:
/// clicks in the empty space to the right of the input must land at the end of
/// the line instead of counting padding cells as characters.
fn row_content_end(frame: &Frame, row: usize) -> usize {
    let cols = frame.cols as usize;
    let last_text = (0..cols)
        .rev()
        .find(|col| {
            frame
                .cell(row, *col)
                .is_some_and(|cell| !cell.spacer && (cell.ch != ' ' || !cell.zero.is_empty()))
        })
        .map(|col| col + 1)
        .unwrap_or(0);
    last_text.max((frame.cursor.col as usize).min(cols))
}

/// Number of characters whose left edge is before `boundary`. The right half
/// of a double-width character is a spacer and must not be counted twice.
fn char_index(frame: &Frame, row: usize, boundary: usize) -> usize {
    (0..boundary.min(frame.cols as usize))
        .filter(|col| frame.cell(row, *col).is_some_and(|cell| !cell.spacer))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_with(lines: &[&str]) -> Frame {
        let cols = lines
            .iter()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or(0)
            .max(1) as u16;
        let rows = lines.len().max(1) as u16;
        let mut frame = Frame::empty(cols, rows);
        for (row, line) in lines.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                frame.cells[row * cols as usize + col].ch = ch;
            }
        }
        frame
    }

    #[test]
    fn selected_text_covers_partial_and_full_rows() {
        let frame = frame_with(&["hello world", "second line"]);
        let selection = Selection {
            start: (0, 6),
            end: (1, 5),
        };
        assert_eq!(
            selected_text(&frame, selection).as_deref(),
            Some("world\nsecond")
        );
        let reversed = Selection {
            start: (1, 5),
            end: (0, 6),
        };
        assert_eq!(
            selected_text(&frame, reversed).as_deref(),
            Some("world\nsecond")
        );
    }

    #[test]
    fn selected_text_unwraps_soft_wrapped_rows() {
        let mut frame = frame_with(&["hello wor", "ld", "next line"]);
        frame.wrapped_rows[0] = true;

        let soft_wrapped = Selection {
            start: (0, 0),
            end: (1, 1),
        };
        assert_eq!(
            selected_text(&frame, soft_wrapped).as_deref(),
            Some("hello world")
        );

        let hard_wrapped = Selection {
            start: (0, 0),
            end: (2, 4),
        };
        assert_eq!(
            selected_text(&frame, hard_wrapped).as_deref(),
            Some("hello world\nnext")
        );
    }

    #[test]
    fn copied_terminal_output_keeps_only_hard_newlines() {
        let mut term = cob_term_core::Terminal::new(10, 4, 100);
        term.feed(b"abcdefghijklmno\r\nnext");
        let frame = term.frame();
        let selection = Selection {
            start: (
                Selection::viewport_row(0, frame.display_offset, frame.history_size),
                0,
            ),
            end: (
                Selection::viewport_row(2, frame.display_offset, frame.history_size),
                3,
            ),
        };
        assert_eq!(
            selected_text(&frame, selection).as_deref(),
            Some("abcdefghijklmno\nnext")
        );
    }

    #[test]
    fn word_bounds_selects_a_runs_of_the_same_class() {
        let frame = frame_with(&["hello world", "a+b,  cd"]);
        assert_eq!(word_bounds(&frame, 0, 1), Some((0, 4)));
        assert_eq!(word_bounds(&frame, 0, 7), Some((6, 10)));
        // Path/operator symbols stay part of the surrounding word.
        assert_eq!(word_bounds(&frame, 1, 1), Some((0, 2)));
        assert_eq!(word_bounds(&frame, 1, 0), Some((0, 2)));
        // Ordinary punctuation still forms its own run.
        assert_eq!(word_bounds(&frame, 1, 3), Some((3, 3)));
    }

    #[test]
    fn word_bounds_selects_quoted_paths_without_the_quotes() {
        let path = "vcom/snicannjconklds/sancmsam/nsainix.txt";
        let quoted = format!("'{path}'");
        let frame = frame_with(&[quoted.as_str()]);
        assert_eq!(word_bounds(&frame, 0, 8), Some((1, path.len())));
        assert_eq!(
            selected_text(
                &frame,
                Selection {
                    start: (0, 1),
                    end: (0, path.len()),
                }
            )
            .as_deref(),
            Some(path)
        );

        let double_quoted = format!("\"{path}\"");
        let frame = frame_with(&[double_quoted.as_str()]);
        assert_eq!(word_bounds(&frame, 0, 8), Some((1, path.len())));
    }

    #[test]
    fn word_bounds_keeps_unquoted_paths_whole() {
        let path = "vcom/snicannjconklds/sancmsam/nsainix.txt";
        let frame = frame_with(&[path]);
        assert_eq!(word_bounds(&frame, 0, 8), Some((0, path.len() - 1)));

        let token = "a/b.c_d-e~f+g\\h";
        let frame = frame_with(&[token]);
        assert_eq!(word_bounds(&frame, 0, 7), Some((0, token.len() - 1)));

        let frame = frame_with(&["a:@%#?=&b"]);
        assert_eq!(
            word_bounds(&frame, 0, 2),
            Some((1, 7)),
            "unspecified symbols remain ordinary punctuation"
        );
    }

    #[test]
    fn logical_line_bounds_follow_soft_wraps() {
        let mut frame = frame_with(&["hello", "world", "next"]);
        frame.wrapped_rows[0] = true;
        assert_eq!(logical_line_bounds(&frame, 0), Some(((0, 0), (1, 4))));
        assert_eq!(logical_line_bounds(&frame, 1), Some(((0, 0), (1, 4))));
        assert_eq!(logical_line_bounds(&frame, 2), Some(((2, 0), (2, 4))));
        assert_eq!(logical_line_bounds(&frame, 9), None);
    }

    #[test]
    fn click_gestures_select_cell_word_and_logical_line() {
        let mut frame = frame_with(&["hello", "world", "next"]);
        frame.wrapped_rows[0] = true;

        assert_eq!(
            selection_for_click(&frame, 0, 1, 1, 0, 0),
            Some(Selection {
                start: (0, 1),
                end: (0, 1),
            })
        );
        assert_eq!(
            selection_for_click(&frame, 2, 2, 2, 0, 0),
            Some(Selection {
                start: (2, 0),
                end: (2, 3),
            })
        );
        let line = selection_for_click(&frame, 1, 2, 3, 0, 0).expect("logical line");
        assert_eq!(
            selected_text(&frame, line).as_deref(),
            Some("helloworld"),
            "triple-click selects the complete soft-wrapped logical line"
        );

        // Viewport rows are converted back to scrollback-stable coordinates.
        assert_eq!(
            selection_for_click(&frame, 0, 1, 1, 5, 10),
            Some(Selection {
                start: (5, 1),
                end: (5, 1),
            })
        );
    }

    #[test]
    fn scrollbar_thumb_tracks_history_and_viewport() {
        assert_eq!(scrollbar_thumb(0, 0, 10), None);
        // The live screen sits at the bottom of the track.
        let (top, height) = scrollbar_thumb(90, 0, 10).expect("thumb");
        assert_eq!((top, height), (0.9, 0.1));
        // Scrolled fully up puts the thumb at the top.
        let (top, _) = scrollbar_thumb(90, 90, 10).expect("thumb");
        assert_eq!(top, 0.0);
    }

    #[test]
    fn scrollbar_pointer_maps_to_a_history_offset() {
        assert_eq!(scrollbar_offset(100.0, 0.0, 100.0, 10.0, 0.0, 90), 0);
        assert_eq!(scrollbar_offset(100.0, 100.0, 100.0, 10.0, 0.0, 90), 90);
        assert_eq!(scrollbar_offset(50.0, 0.0, 100.0, 10.0, 5.0, 90), 45);
    }

    #[test]
    fn a_selection_reaching_scrollback_counts_as_text() {
        let mut frame = frame_with(&["   "]);
        frame.history_size = 10;
        frame.display_offset = 0;

        assert!(selection_has_text(
            &frame,
            Some(Selection {
                start: (2, 0),
                end: (4, 2),
            })
        ));
        assert!(!selection_has_text(
            &frame,
            Some(Selection {
                start: (10, 0),
                end: (10, 2),
            })
        ));
        assert!(!selection_has_text(
            &frame,
            Some(Selection {
                start: (2, 0),
                end: (2, 0),
            })
        ));
        assert!(!selection_has_text(&frame, None));
    }
}
