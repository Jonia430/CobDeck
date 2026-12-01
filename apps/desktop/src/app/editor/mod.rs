//! Editor: open files, save/autosave, find/replace, diff, navigation and rendering.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

use crate::fs_service::{FilesService, FsReply, ServiceFile};

mod diff;
mod find;
pub(super) mod fold;
mod image;
mod nav;
mod remote_watch;
mod scrollbar;

use self::diff::diff_side_copy_text;
pub(super) use self::fold::EditorFoldModel;

/// Upper bound on rendered lines for the plain-text editor. The viewport only
/// builds the visible slice, but the index is rebuilt from the whole buffer
/// after every edit, so a pathological file needs a ceiling. Buffers above it
/// show a notice instead of silently hiding the tail.
const EDITOR_MAX_LINES: usize = 100_000;

/// Longest line the editor lays out. A minified file can be one multi-megabyte
/// line; shaping all of it would stall the frame, so the visible text is cut
/// after this many columns and marked with an ellipsis.
const EDITOR_MAX_LINE_COLUMNS: usize = 4_000;

/// Largest clipboard payload the editor will insert. Undo keeps up to 100
/// snapshots of the whole buffer, so a very large paste could pin gigabytes;
/// refusing with a visible message is better than freezing the window.
const EDITOR_MAX_PASTE_BYTES: usize = 8 * 1024 * 1024;

/// Byte ranges for every editor line, built once per frame so the virtualized
/// list can address a row in O(1). A trailing newline produces an empty last
/// line, matching `str::split('\n')`.
pub(super) struct EditorLineIndex {
    ranges: Vec<Range<usize>>,
    /// Longest line in characters, capped at [`EDITOR_MAX_LINE_COLUMNS`];
    /// drives the horizontal scroll extent.
    max_columns: usize,
    /// Byte length of the text the ranges were built from.
    text_len: usize,
    /// Logical lines beyond the render cap; zero unless the buffer was cut.
    hidden_lines: usize,
    /// `OpenFile::id` and `OpenFile::version` of the buffer the ranges belong
    /// to; see [`Self::fits`].
    tab: u64,
    version: u64,
}

impl EditorLineIndex {
    fn new(text: &str, tab: u64, version: u64, max_lines: usize) -> Self {
        let mut ranges = Vec::new();
        let mut max_columns = 0;
        let mut columns = 0;
        let mut start = 0;
        let mut total_lines = 0usize;
        for (offset, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                total_lines += 1;
                if ranges.len() < max_lines {
                    ranges.push(start..offset);
                    max_columns = max_columns.max(columns);
                }
                start = offset + 1;
                columns = 0;
            } else if byte & 0xC0 != 0x80 {
                // Count UTF-8 scalar values rather than continuation bytes.
                columns += 1;
            }
        }
        // The segment after the last newline is a line too, even when empty,
        // matching `str::split('\n')`.
        total_lines += 1;
        if ranges.len() < max_lines {
            ranges.push(start..text.len());
            max_columns = max_columns.max(columns);
        }
        Self {
            hidden_lines: total_lines.saturating_sub(ranges.len()),
            ranges,
            max_columns: max_columns.min(EDITOR_MAX_LINE_COLUMNS),
            text_len: text.len(),
            tab,
            version,
        }
    }

    fn len(&self) -> usize {
        self.ranges.len()
    }

    /// Ranges stay valid only for the exact buffer they were built from.
    ///
    /// `tab` and `version` identify that buffer: the id is unique per
    /// `OpenFile` (so reopening a path cannot reuse the old index, even at
    /// version 0) and every mutation goes through `OpenFile::touch`, which bumps
    /// the version. That makes this an O(1) test; it used to walk every line and
    /// check the boundaries on each repaint.
    ///
    /// The byte length is kept as a cheap smoke check: a mutation path that ever
    /// skipped `touch` would still have to change the size to slice out of
    /// bounds, and any resize rebuilds instead.
    fn fits(&self, tab: u64, version: u64, text: &str) -> bool {
        self.tab == tab && self.version == version && self.text_len == text.len()
    }

    /// Byte range of line `index`, past the end when the buffer is shorter.
    fn range(&self, index: usize) -> Option<Range<usize>> {
        self.ranges.get(index).cloned()
    }

    /// Line index (0-based) of a byte offset, without scanning the buffer.
    ///
    /// The editor asks for the caret's line on every paint; `ranges` is sorted
    /// by start, so this is a binary search instead of a scan from byte zero
    /// over a buffer that can be megabytes long.
    fn line_of(&self, offset: usize) -> usize {
        self.ranges
            .partition_point(|range| range.start <= offset)
            .saturating_sub(1)
    }
}

/// Whether a freshly loaded `incoming` tab may replace the tab already open at
/// the same path. A dirty buffer is protected: reloading the file from disk
/// (or a stale diff rebuild) must not discard edits the user has not saved.
fn may_replace_editor(existing: &OpenFile, incoming: &OpenFile) -> bool {
    !existing.dirty() || existing.text == incoming.text
}

/// Indices to close for `scope`, relative to `target`. Ascending, so callers
/// can remove from the back and keep the remaining indices valid.
///
/// `dirty` is consulted only by `Saved`, which closes every tab without
/// unsaved changes and must leave the dirty ones open.
fn editor_close_targets(
    len: usize,
    target: usize,
    scope: EditorCloseScope,
    dirty: impl Fn(usize) -> bool,
) -> Vec<usize> {
    if target >= len {
        return Vec::new();
    }
    match scope {
        EditorCloseScope::This => vec![target],
        EditorCloseScope::Others => (0..len).filter(|index| *index != target).collect(),
        EditorCloseScope::Right => (target + 1..len).collect(),
        EditorCloseScope::Left => (0..target).collect(),
        EditorCloseScope::Saved => (0..len).filter(|index| !dirty(*index)).collect(),
        EditorCloseScope::All => (0..len).collect(),
    }
}

/// Cut a line to the layout budget. Returns the visible slice and whether
/// content was dropped; callers append an ellipsis.
fn clamp_editor_line(line: &str) -> (&str, bool) {
    match line.char_indices().nth(EDITOR_MAX_LINE_COLUMNS) {
        Some((offset, _)) => (&line[..offset], true),
        None => (line, false),
    }
}

/// Number of indentation guides a line gets: one per two leading spaces (the
/// width the Tab key inserts). Only spaces count — the editor does not expand
/// tabs — and the depth is capped so a pathological line cannot add thousands
/// of elements to one row.
fn indent_guide_levels(line: &str) -> usize {
    (line.bytes().take_while(|byte| *byte == b' ').count() / 2).min(30)
}

/// Expand a byte offset to the identifier-like run around it (double-click).
fn word_range(text: &str, offset: usize) -> (usize, usize) {
    let offset = editor_floor_char_boundary(text, offset);
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let start = text[..offset]
        .char_indices()
        .rev()
        .find(|(_, ch)| !is_word(*ch))
        .map(|(index, ch)| index + ch.len_utf8())
        .unwrap_or(0);
    let end = text[offset..]
        .char_indices()
        .find(|(_, ch)| !is_word(*ch))
        .map(|(index, _)| offset + index)
        .unwrap_or(text.len());
    (start, end)
}

/// The logical line around `cursor`, including its trailing newline. This is
/// what Ctrl+C / Ctrl+X copy when there is no selection, like VS Code.
fn line_range(text: &str, cursor: usize) -> (usize, usize) {
    let cursor = editor_floor_char_boundary(text, cursor);
    let start = text[..cursor]
        .rfind('\n')
        .map(|index| index + 1)
        .unwrap_or(0);
    let end = text[cursor..]
        .find('\n')
        .map(|offset| cursor + offset + 1)
        .unwrap_or(text.len());
    (start, end)
}

/// Apply a navigation or edit key to `file`. Returns whether the key belongs
/// to the editor at all; printable keys do not, so the handler leaves them to
/// WM_CHAR.
///
/// This is the whole key vocabulary of the text area, kept free of app state
/// so a test can drive it directly: the IME composition mark is never
/// consulted here, which is what lets Backspace, Delete, Enter and the arrows
/// work right after a cancelled composition.
fn apply_editor_text_key(file: &mut OpenFile, key: &str, shift: bool) -> bool {
    let edit = match key {
        "backspace" | "delete" | "enter" | "tab" => true,
        "left" | "right" | "up" | "down" | "home" | "end" => false,
        // Don't consume printable keys: the platform translates them into
        // WM_CHAR, which reaches the input handler (and IME).
        _ => return false,
    };
    // Where a shift-extended selection starts when none is active yet.
    let anchor_before = file.selection_anchor.unwrap_or(file.cursor);
    match key {
        "left" => {
            if !shift && let Some(range) = file.selection_range() {
                file.cursor = range.start;
            } else if let Some((index, _)) = file.text[..file.cursor].char_indices().next_back() {
                file.cursor = index;
            }
        }
        "right" => {
            if !shift && let Some(range) = file.selection_range() {
                file.cursor = range.end;
            } else if let Some(ch) = file.text[file.cursor..].chars().next() {
                file.cursor += ch.len_utf8();
            }
        }
        "up" | "down" => move_cursor_line(file, key == "down"),
        "home" => {
            file.cursor = file.text[..file.cursor]
                .rfind('\n')
                .map(|index| index + 1)
                .unwrap_or(0);
        }
        "end" => {
            file.cursor = file.text[file.cursor..]
                .find('\n')
                .map(|offset| file.cursor + offset)
                .unwrap_or(file.text.len());
        }
        "backspace" => {
            if let Some(range) = file.selection_range() {
                replace_editor_text(file, range, "", true);
            } else {
                remove_before_caret(file);
            }
        }
        "delete" => {
            if let Some(range) = file.selection_range() {
                replace_editor_text(file, range, "", true);
            } else {
                remove_after_caret(file);
            }
        }
        "enter" => {
            if let Some(range) = file.selection_range() {
                replace_editor_text(file, range, "\n", true);
            } else {
                // The buffer is always LF; `write_file_encoded` restores the
                // file's CRLF/CR when saving.
                insert_at_caret(file, "\n");
            }
        }
        "tab" => {
            if let Some(range) = file.selection_range() {
                replace_editor_text(file, range, "  ", true);
            } else {
                insert_at_caret(file, "  ");
            }
        }
        _ => unreachable!("the key was matched above"),
    }
    if !edit {
        if shift {
            file.selection_anchor = Some(anchor_before);
        } else {
            file.selection_anchor = None;
        }
    }
    true
}

/// Intersection of an absolute selection with one line, rebased to the line.
/// Returns `None` when the selection does not reach the line at all; the
/// subtraction must stay lazy or a selection before the line underflows.
fn line_selection(line: &Range<usize>, selection: &Range<usize>) -> Option<Range<usize>> {
    let from = selection.start.max(line.start);
    let to = selection.end.min(line.end);
    if from < to {
        Some(from - line.start..to - line.start)
    } else {
        None
    }
}

fn selection_highlight(theme: &theme::ThemeSnapshot) -> HighlightStyle {
    HighlightStyle {
        background_color: Some(Hsla::from(rgb(theme.selection()))),
        ..Default::default()
    }
}

/// Combine the scanner's token runs (text colour only) with the background
/// runs of find matches and the selection. `StyledText` requires sorted,
/// non-overlapping ranges, so the two sets are cut at every shared boundary;
/// where an overlay covers a token the overlay wins for the fields it sets (a
/// find match keeps its background, the current match its own text colour) and
/// the token colour still applies on the rest of the line.
fn merge_editor_highlights(
    tokens: Vec<(Range<usize>, HighlightStyle)>,
    mut overlays: Vec<(Range<usize>, HighlightStyle)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    overlays.sort_by_key(|(range, _)| range.start);
    if tokens.is_empty() {
        return overlays;
    }
    if overlays.is_empty() {
        return tokens;
    }
    let mut cuts: Vec<usize> = Vec::with_capacity(tokens.len() * 2 + overlays.len() * 2);
    for (range, _) in tokens.iter().chain(overlays.iter()) {
        cuts.push(range.start);
        cuts.push(range.end);
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut merged: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(cuts.len());
    let (mut token_at, mut overlay_at) = (0, 0);
    for window in cuts.windows(2) {
        let (start, end) = (window[0], window[1]);
        if start >= end {
            continue;
        }
        while token_at < tokens.len() && tokens[token_at].0.end <= start {
            token_at += 1;
        }
        while overlay_at < overlays.len() && overlays[overlay_at].0.end <= start {
            overlay_at += 1;
        }
        // Both inputs are disjoint, so at most one of each covers the window.
        let token = tokens
            .get(token_at)
            .filter(|(range, _)| range.start <= start && start < range.end)
            .map(|(_, style)| *style);
        let overlay = overlays
            .get(overlay_at)
            .filter(|(range, _)| range.start <= start && start < range.end)
            .map(|(_, style)| *style);
        let Some(style) = combine_highlight(token, overlay) else {
            continue;
        };
        match merged.last_mut() {
            Some((last, last_style)) if last.end == start && *last_style == style => last.end = end,
            _ => merged.push((start..end, style)),
        }
    }
    merged
}

/// The token style with the overlay's fields applied over it. `None` when the
/// result paints nothing, so the line keeps its base colour there.
fn combine_highlight(
    token: Option<HighlightStyle>,
    overlay: Option<HighlightStyle>,
) -> Option<HighlightStyle> {
    let mut style = token.unwrap_or_default();
    if let Some(overlay) = overlay {
        if overlay.color.is_some() {
            style.color = overlay.color;
        }
        if overlay.background_color.is_some() {
            style.background_color = overlay.background_color;
        }
        if overlay.font_weight.is_some() {
            style.font_weight = overlay.font_weight;
        }
        if overlay.font_style.is_some() {
            style.font_style = overlay.font_style;
        }
    }
    (style != HighlightStyle::default()).then_some(style)
}

/// One row of the flattened diff list. Unchanged regions become a toggle row
/// plus one row per visible context line, so every entry is the same height and
/// `uniform_list` can lay them out without measuring each row.
#[derive(Clone, Copy)]
pub(super) enum DiffListRow {
    GapToggle {
        gap_index: usize,
        count: usize,
    },
    Context {
        old_line: usize,
        new_line: usize,
    },
    Line {
        row_index: usize,
        revert_hunk: Option<usize>,
    },
}

/// Replace an open tab's buffer from a fresh disk read while keeping the
/// version monotonic: the editor line-index cache keys on `(path, version)`, so
/// a fresh `OpenFile` starting at version 0 would reuse the old text's index.
pub(super) fn replace_open_file_from_content(
    editor: &mut OpenFile,
    content: FileContent,
    preserve_cursor: bool,
) {
    let version = editor.version;
    let cursor = editor.cursor;
    let preview = editor.tab_preview;
    let markdown_preview = editor.preview;
    *editor = OpenFile::from_content(content);
    editor.adopt_revision_of(version);
    editor.preview = markdown_preview;
    if preserve_cursor {
        editor.cursor = editor_floor_char_boundary(&editor.text, cursor);
        editor.tab_preview = preview;
    }
}

/// Insert `text` at the caret (Enter and Tab without a selection).
///
/// The four inline edits below and [`replace_editor_text`] are the only writers
/// of `OpenFile::text` outside a reload; each takes an undo snapshot and then
/// calls [`OpenFile::touch`], which owns the content revision and the dirty
/// flag.
pub(super) fn insert_at_caret(file: &mut OpenFile, text: &str) {
    if text.is_empty() {
        return;
    }
    push_undo(file);
    file.adjust_folds_for_edit(
        file.cursor,
        file.cursor,
        text.len(),
        text.matches('\n').count(),
    );
    file.text.insert_str(file.cursor, text);
    file.cursor += text.len();
    file.selection_anchor = None;
    file.error = None;
    file.touch();
    file.tab_preview = false;
}

/// Backspace without a selection: remove the character before the caret.
pub(super) fn remove_before_caret(file: &mut OpenFile) {
    let Some((index, _)) = file.text[..file.cursor].char_indices().next_back() else {
        return;
    };
    push_undo(file);
    file.adjust_folds_for_edit(index, file.cursor, 0, 0);
    file.text.remove(index);
    file.cursor = index;
    file.selection_anchor = None;
    file.error = None;
    file.touch();
    file.tab_preview = false;
}

/// Delete without a selection: remove the character after the caret.
pub(super) fn remove_after_caret(file: &mut OpenFile) {
    let Some(ch) = file.text[file.cursor..].chars().next() else {
        return;
    };
    let end = file.cursor + ch.len_utf8();
    push_undo(file);
    file.adjust_folds_for_edit(file.cursor, end, 0, 0);
    file.text.replace_range(file.cursor..end, "");
    file.selection_anchor = None;
    file.error = None;
    file.touch();
    file.tab_preview = false;
}

impl CobDeckApp {
    pub(super) fn open_git_file(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_at(path, None, window, cx);
    }

    pub(super) fn open_at(
        &mut self,
        path: &str,
        line: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_at_column(path, line, 0, window, cx);
    }

    /// Open a file in the active pane's backend. One path for local and SSH:
    /// [`crate::fs_service::FilesService`] returns a ready result locally and a
    /// channel for SFTP, so this handler never branches on the backend.
    pub(super) fn open_at_column(
        &mut self,
        path: &str,
        line: Option<usize>,
        column: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_service_path(path, line, column, true, cx);
        window.activate_window();
        cx.notify();
    }

    /// Open a file from an async completion, where no `Window` is available.
    pub(super) fn open_in_active_pane(
        &mut self,
        path: &str,
        line: Option<usize>,
        column: usize,
        cx: &mut Context<Self>,
    ) {
        self.open_service_path(path, line, column, true, cx);
    }

    /// Open a file in the active pane's backend. One path for local and SSH:
    /// [`crate::fs_service::FilesService`] returns a ready result locally and a
    /// channel for SFTP, so this handler never branches on the backend.
    fn open_service_path(
        &mut self,
        path: &str,
        line: Option<usize>,
        column: usize,
        remember: bool,
        cx: &mut Context<Self>,
    ) {
        let ticket = self.begin_editor_open();
        let remote = self.workspace_remote().is_some();
        let target = NavPosition {
            path: path.to_string(),
            line: line.unwrap_or(1).saturating_sub(1),
            column,
        };
        // Re-clicking a file that is already open focuses its tab: reloading
        // from disk would throw away edits that have not been saved.
        if let Some(index) = self.editors.iter().position(|file| file.path == path) {
            if remember && index != self.active_editor {
                self.remember_position(&target);
            }
            self.active_editor = index;
            self.focus_editor_pending = true;
            self.reveal_editor_drawer();
            // Switching to an already-open remote tab should not wait for the
            // periodic poll if an agent changed the file meanwhile.
            self.remote_editor_check_now(cx);
            if let Some(line) = line
                && let Some(file) = self.active_file_mut()
            {
                file.cursor = line_column_offset(&file.text, line.saturating_sub(1), column);
                self.reveal_editor_cursor();
            }
            self.reveal_open_path(path, remote, cx);
            cx.notify();
            return;
        }

        let Some(service) = self.files_service() else {
            // A pane without a resolved backend (no workspace root, or an SFTP
            // channel still connecting) must not swallow the click.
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
        let remote_fs = match &service {
            FilesService::Remote(fs) => Some(fs.clone()),
            FilesService::Local(_) => None,
        };
        match service.read_file(path) {
            FsReply::Ready(result) => {
                self.finish_open(
                    result, path, line, column, remote, remote_fs, remember, ticket, cx,
                );
            }
            FsReply::Pending(rx) => {
                let path = path.to_string();
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.recv().await else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.finish_open(
                            result, &path, line, column, remote, remote_fs, remember, ticket, cx,
                        );
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_open(
        &mut self,
        result: Result<ServiceFile, FsError>,
        path: &str,
        line: Option<usize>,
        column: usize,
        remote: bool,
        remote_fs: Option<RemoteFs>,
        remember: bool,
        ticket: u64,
        cx: &mut Context<Self>,
    ) {
        // A newer click superseded this load; opening it now would steal the
        // tab the user is actually looking at.
        if ticket != self.editor_open_seq {
            return;
        }
        match result {
            Ok(file) => {
                let mut file = OpenFile::from_service(file, remote_fs);
                if let Some(line) = line {
                    file.cursor = line_column_offset(&file.text, line.saturating_sub(1), column);
                }
                let target = NavPosition {
                    path: path.to_string(),
                    line: line.unwrap_or(1).saturating_sub(1),
                    column,
                };
                if remember {
                    self.remember_position(&target);
                }
                self.set_active_file(file, false, cx);
                self.reveal_open_path(path, remote, cx);
                self.reveal_editor_cursor();
                self.focus_editor_pending = true;
            }
            Err(error) => {
                // Opening from Git/Search has nothing to do with the FILES
                // tree; report it where the user will see it.
                self.error = Some(error.to_string());
            }
        }
        cx.notify();
    }

    fn reveal_open_path(&mut self, path: &str, _remote: bool, cx: &mut Context<Self>) {
        self.reveal_path(path, cx);
    }

    pub(super) fn save_open_file(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(active_path) = self
            .editors
            .get(self.active_editor)
            .map(|file| file.path.clone())
        else {
            return;
        };
        let Some(index) = self
            .editors
            .iter()
            .position(|file| file.path == active_path)
        else {
            return;
        };
        let _ = self.save_file_at(index, force, cx);
        self.refresh_diff_models(cx);
    }

    /// Save every dirty buffer. Returns whether every save has completed
    /// synchronously (a remote write finishes later).
    pub(super) fn save_all_open_files(&mut self, cx: &mut Context<Self>) -> bool {
        let ids: Vec<u64> = self
            .editors
            .iter()
            .filter(|file| file.dirty() && !file.read_only && !file.binary && !file.truncated)
            .map(|file| file.id)
            .collect();
        if ids.is_empty() {
            return true;
        }
        let mut all = true;
        for id in ids {
            if let Some(index) = self.editors.iter().position(|file| file.id == id) {
                all &= self.save_file_at(index, false, cx);
            }
        }
        self.refresh_diff_models(cx);
        all
    }

    pub(super) fn save_file_at(
        &mut self,
        index: usize,
        force: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(file) = self.editors.get(index) else {
            return false;
        };
        if file.binary || file.read_only || file.truncated {
            return true;
        }
        // A remote write is already in flight; starting a second one would let
        // two results race over the same buffer.
        if file.saving {
            return false;
        }
        let (id, path, text, etag, remote, encoding, eol) = (
            file.id,
            file.save_path.clone().unwrap_or_else(|| file.path.clone()),
            file.text.clone(),
            file.etag.clone(),
            file.remote.clone(),
            file.encoding,
            file.eol,
        );
        let Some(service) = self.files_service_for(remote.clone()) else {
            return false;
        };
        let expected = (!etag.is_empty()).then_some(etag.as_str());
        let is_remote = remote.is_some();
        match service.write_file_encoded(&path, &text, encoding, eol, expected, force) {
            FsReply::Ready(result) => self.finish_save(id, result, &text, is_remote, cx),
            FsReply::Pending(rx) => {
                if let Some(file) = self.editors.iter_mut().find(|file| file.id == id) {
                    file.saving = true;
                }
                let saved_text = text;
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.recv().await else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.finish_save(id, result, &saved_text, is_remote, cx);
                    });
                })
                .detach();
                // Not saved yet: closing the tab must wait for the callback.
                false
            }
        }
    }

    /// Apply one write result to the tab it belongs to. Matching by tab id
    /// matters: by the time an SFTP write lands the tab may be gone, and the
    /// same path may be open in a new tab that must not inherit this result.
    fn finish_save(
        &mut self,
        id: u64,
        result: Result<WriteResult, FsError>,
        saved_text: &str,
        remote: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(position) = self.editors.iter().position(|file| file.id == id) else {
            return false;
        };
        let saved = match result {
            Ok(written) => {
                let file = &mut self.editors[position];
                file.saving = false;
                // SFTP does not report a modified time; keep the one from the
                // last read instead of writing a misleading zero.
                if !remote {
                    file.mtime = written.mtime;
                }
                file.size = written.size;
                file.etag = written.etag;
                file.set_original(saved_text.to_string());
                file.error = None;
                file.conflict = None;
                file.external_change = None;
                true
            }
            Err(FsError::Conflict {
                current_etag,
                mtime,
                size,
            }) => {
                let file = &mut self.editors[position];
                file.saving = false;
                file.close_after_save = false;
                file.conflict = Some(ConflictState {
                    current_etag,
                    mtime,
                    size,
                });
                false
            }
            Err(error) => {
                let file = &mut self.editors[position];
                file.saving = false;
                file.close_after_save = false;
                file.error = Some(error.to_string());
                false
            }
        };
        if saved {
            self.schedule_git_refresh(cx);
            // Quick Diff compares the buffer with the index copy, so a save
            // does not move the marks; the call only picks up a buffer that
            // changed while the write was in flight.
            self.refresh_quick_diff(cx);
            // The user asked to close while the write was in flight; now that
            // it landed the tab can go.
            if self.editors[position].close_after_save {
                self.close_editor_at(position, cx);
            }
        }
        cx.notify();
        saved
    }

    pub(super) fn autosave_dirty_files(&mut self, cx: &mut Context<Self>) {
        let dirty: Vec<String> = self
            .editors
            .iter()
            .filter(|file| {
                file.dirty() && !file.binary && !file.read_only && file.conflict.is_none()
            })
            .map(|file| file.path.clone())
            .collect();
        for path in dirty {
            if let Some(index) = self.editors.iter().position(|file| file.path == path) {
                let _ = self.save_file_at(index, false, cx);
            }
        }
        self.refresh_diff_models(cx);
    }

    /// Run the debounced work that follows an edit: the Quick Diff gutter
    /// follows the buffer, and the autosave timer lands the write.
    ///
    /// Every edit path calls this instead of scheduling each piece itself, so
    /// a new input path cannot update the buffer without refreshing the marks.
    pub(super) fn schedule_after_edit(&mut self, cx: &mut Context<Self>) {
        self.prune_editor_folds();
        self.schedule_quick_diff(cx);
        // Off and focus-change modes do not run a timer. Focus-change saves are
        // performed when the active editor or workspace changes; window-change
        // saves are performed from `render` when activation drops.
        if !matches!(self.settings.editor.auto_save, AutoSaveMode::AfterDelay) {
            return;
        }
        let delay = self.settings.editor.auto_save_delay_ms.max(50);
        self.autosave_generation = self.autosave_generation.wrapping_add(1);
        let generation = self.autosave_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.autosave_generation == generation {
                    this.autosave_dirty_files(cx);
                }
            });
        })
        .detach();
    }

    /// Reload the active editor from disk after an external change. Keeps the
    /// cursor and the preview flag but discards the buffer's edits.
    pub(super) fn reload_active_from_disk(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.active_file() else {
            return;
        };
        let path = file.path.clone();
        let cursor = file.cursor;
        let preview = file.tab_preview;
        let remote = file.remote.clone();
        let Some(service) = self.files_service_for(remote.clone()) else {
            return;
        };
        match service.read_file(&path) {
            FsReply::Ready(result) => {
                self.apply_reloaded_from_disk(result, remote, cursor, preview, cx);
            }
            FsReply::Pending(rx) => {
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.recv().await else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.apply_reloaded_from_disk(result, remote, cursor, preview, cx);
                    });
                })
                .detach();
            }
        }
    }

    /// Build a tab from a service read, applying the cursor and preview policy
    /// shared by every in-place reload. Keeping this in one place stops the
    /// external-change and conflict paths from drifting apart.
    fn reloaded_open_file(
        content: ServiceFile,
        remote: Option<RemoteFs>,
        cursor: Option<usize>,
        preview: bool,
    ) -> OpenFile {
        let mut file = OpenFile::from_service(content, remote);
        if let Some(cursor) = cursor {
            file.cursor = editor_floor_char_boundary(&file.text, cursor);
        }
        file.tab_preview = preview;
        file
    }

    fn apply_reloaded_from_disk(
        &mut self,
        result: Result<ServiceFile, FsError>,
        remote: Option<RemoteFs>,
        cursor: usize,
        preview: bool,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(content) => {
                let file = Self::reloaded_open_file(content, remote, Some(cursor), preview);
                self.replace_active_file(file, preview, cx);
            }
            Err(error) => self.tree.error = Some(error.to_string()),
        }
        cx.notify();
    }

    pub(super) fn close_open_file(&mut self, cx: &mut Context<Self>) {
        let index = self.active_editor;
        self.close_editor_at(index, cx);
    }

    /// Pretty-print the active JSON buffer in place.
    ///
    /// Formatting is buffer-local, so a remote tab behaves like a local one:
    /// the edit goes through the normal undo/dirty path and the save writes it
    /// back through SFTP. One undo step restores the original bytes, which is
    /// the point for a minified file that is only being read.
    pub(super) fn format_json_document(&mut self, cx: &mut Context<Self>) {
        let invalid = self.tr("Invalid JSON", "JSON 格式无效");
        let Some(file) = self.active_file_mut() else {
            return;
        };
        if file.binary || file.read_only || file.diff.is_some() || file.language != "json" {
            return;
        }
        let formatted = match cob_fs::json_format::pretty_json(&file.text) {
            Ok(formatted) => formatted,
            Err(error) => {
                file.error = Some(format!("{invalid}: {}", error.message));
                cx.notify();
                return;
            }
        };
        if formatted == file.text {
            file.error = None;
            cx.notify();
            return;
        }
        replace_editor_text(file, 0..file.text.len(), &formatted, true);
        file.cursor = 0;
        self.editor_lines_scroll
            .scroll_to_item(0, ScrollStrategy::Top);
        self.focus_editor_pending = true;
        cx.notify();
    }

    /// Show the rendered Markdown view instead of the source, or go back to
    /// editing. Only Markdown tabs have a preview.
    pub(super) fn toggle_markdown_preview(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.active_file_mut() else {
            return;
        };
        if file.binary || file.language != "markdown" {
            return;
        }
        file.preview = !file.preview;
        if !file.preview {
            self.markdown_cache.clear();
            self.focus_editor_pending = true;
        }
        cx.notify();
    }

    /// Line ranges for `file`, rebuilt only when the buffer changes.
    ///
    /// The editor and the diff's working-tree column both address lines by
    /// index, so they share one index. The index carries the `(tab, version)`
    /// it was built for, so a lookup costs two integer compares instead of a
    /// scan over every line.
    fn editor_line_index(&self, file: &OpenFile) -> Rc<EditorLineIndex> {
        let cached = {
            let cache = self.editor_lines_cache.borrow();
            cache.as_ref().and_then(|(path, lines)| {
                (path == &file.path && lines.fits(file.id, file.version, &file.text))
                    .then(|| lines.clone())
            })
        };
        match cached {
            Some(lines) => lines,
            None => {
                let lines = Rc::new(EditorLineIndex::new(
                    &file.text,
                    file.id,
                    file.version,
                    EDITOR_MAX_LINES,
                ));
                *self.editor_lines_cache.borrow_mut() = Some((file.path.clone(), lines.clone()));
                lines
            }
        }
    }

    /// Foldable ranges and visible rows for `file`, rebuilt only when the
    /// buffer, language or folded set changes.
    fn editor_fold_model(&self, file: &OpenFile) -> Rc<EditorFoldModel> {
        let lines = self.editor_line_index(file);
        let cached = {
            let cache = self.editor_folds_cache.borrow();
            cache.as_ref().and_then(|model| {
                (model.tab == file.id
                    && model.version == file.version
                    && model.language == file.language)
                    .then(|| model.clone())
            })
        };
        if let Some(model) = cached {
            if model.fold_revision == file.fold_revision {
                return model;
            }
            let refreshed = Rc::new(model.with_folds(&file.folded, file.fold_revision));
            *self.editor_folds_cache.borrow_mut() = Some(refreshed.clone());
            return refreshed;
        }
        let model = Rc::new(EditorFoldModel::build(
            lines,
            file.id,
            file.version,
            &file.language,
            file.fold_revision,
            &file.text,
            &file.folded,
        ));
        *self.editor_folds_cache.borrow_mut() = Some(model.clone());
        model
    }

    /// Collapse or expand the fold that starts at `line`.
    pub(super) fn toggle_editor_fold(&mut self, line: usize, cx: &mut Context<Self>) {
        let Some(file) = self.active_file() else {
            return;
        };
        if file.diff.is_some() || file.binary {
            return;
        }
        let model = self.editor_fold_model(file);
        let Some(range) = model.range_for(line) else {
            return;
        };
        let Some(offset) = model.line_start(line) else {
            return;
        };
        let folded = file.folded.contains(&offset);
        let (cursor_line, _) = file.cursor_line_column();
        if let Some(file) = self.active_file_mut() {
            if folded {
                file.folded.remove(&offset);
            } else {
                file.folded.insert(offset);
                // A caret inside the hidden lines would be invisible.
                if cursor_line > line && cursor_line <= range.end {
                    file.cursor = line_column_offset(&file.text, line, 0);
                    file.selection_anchor = None;
                }
            }
            file.fold_revision = file.fold_revision.wrapping_add(1);
        }
        cx.notify();
    }

    /// Collapse the region at the caret: its own fold, or the enclosing one.
    fn editor_fold_at_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.active_file() else {
            return;
        };
        if file.diff.is_some() || file.binary {
            return;
        }
        let (line, _) = file.cursor_line_column();
        let model = self.editor_fold_model(file);
        let target = model
            .range_for(line)
            .or_else(|| model.containing_range(line));
        let Some(range) = target else {
            return;
        };
        self.toggle_editor_fold(range.start, cx);
    }

    /// Expand every fold hiding the caret, or the fold starting there.
    fn editor_unfold_at_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.active_file() else {
            return;
        };
        if file.diff.is_some() {
            return;
        }
        let (line, _) = file.cursor_line_column();
        let model = self.editor_fold_model(file);
        let mut offsets = model.folded_offsets_containing(line, &file.folded);
        if model.is_foldable(line)
            && let Some(offset) = model.line_start(line)
            && file.folded.contains(&offset)
        {
            offsets.push(offset);
        }
        offsets.sort_unstable();
        offsets.dedup();
        if offsets.is_empty() {
            return;
        }
        if let Some(file) = self.active_file_mut() {
            for offset in offsets {
                file.folded.remove(&offset);
            }
            file.fold_revision = file.fold_revision.wrapping_add(1);
        }
        cx.notify();
    }

    /// Drop folded offsets that no longer name a line start. An edit that
    /// merged lines can leave one behind; it must not later coincide with a
    /// different line's start.
    fn prune_editor_folds(&mut self) {
        let Some(file) = self.active_file() else {
            return;
        };
        if file.folded.is_empty() {
            return;
        }
        let lines = self.editor_line_index(file);
        let mut valid = HashSet::with_capacity(file.folded.len());
        for &offset in &file.folded {
            let at = lines.ranges.partition_point(|range| range.start < offset);
            if lines
                .ranges
                .get(at)
                .is_some_and(|range| range.start == offset)
            {
                valid.insert(offset);
            }
        }
        if valid.len() == file.folded.len() {
            return;
        }
        if let Some(file) = self.active_file_mut() {
            file.folded = valid;
            file.fold_revision = file.fold_revision.wrapping_add(1);
        }
    }

    /// The Markdown preview, rendered by `gpui_base`'s `TextView` (KIT-1).
    ///
    /// The component parses, measures and virtualizes the document itself;
    /// this only enforces the size cap and hands over the theme and the code
    /// highlighter. An empty document still shows the empty-state line rather
    /// than a blank pane.
    pub(super) fn render_markdown_preview(&self, file: &OpenFile) -> AnyElement {
        if file.text.trim().is_empty() {
            return div()
                .p_4()
                .text_sm()
                .text_color(rgba(self.theme.muted))
                .child("Nothing to preview")
                .into_any_element();
        }
        // A local Markdown tab resolves its relative image paths against its
        // own directory; a remote tab keeps alt text because the read would
        // have to go over SFTP.
        let local_root = file
            .remote
            .is_none()
            .then(|| self.workspaces.active_local_root())
            .flatten();
        let base_dir =
            local_root.and_then(|root| root.join(&file.path).parent().map(Path::to_path_buf));
        markdown::render_preview(
            &self.theme,
            &self.markdown_cache,
            file.id,
            file.version,
            &file.text,
            &self.terminal_font,
            markdown::ImageBases {
                base_dir: base_dir.as_deref(),
                root: local_root,
            },
        )
    }

    /// Map a point in editor-body coordinates (the line list's scroll offset
    /// already removed) to a zero-based line and character column.
    ///
    /// Painting and hit testing share [`editor_cell_width`] and
    /// [`editor_column_at_x`]: the caret overlay is placed at the cell offset
    /// of the caret's column, and a click resolves to the column of the cell
    /// under it. Neither counts the caret as a character, so the text never
    /// shifts when the caret moves and the two cannot drift apart.
    fn editor_point_to_line_column(
        &self,
        local_x: f32,
        local_y: f32,
        content_height: Option<f32>,
    ) -> (usize, usize) {
        let padding = f32::from(self.ui_px(EDITOR_PADDING));
        let gutter = f32::from(self.ui_px(EDITOR_GUTTER));
        let Some(file) = self.active_file() else {
            return (0, 0);
        };
        let lines = self.editor_line_index(file);
        let folds = self.editor_fold_model(file);
        // `uniform_list` paints only the visible rows; a folded buffer has
        // fewer rows than lines, and a click addresses the row under it.
        let row_count = folds.rows.len();
        let line_height = content_height.map_or(self.editor_line_height, |height| {
            measured_editor_line_height(self.editor_line_height, height, row_count, padding)
        });
        let row = editor_line_at_y(local_y, line_height, padding);
        let line = folds
            .rows
            .get(row)
            .copied()
            .or_else(|| folds.rows.last().copied())
            .unwrap_or(0);
        let text = lines
            .range(line)
            .map(|range| &file.text[range])
            .unwrap_or("");
        // Only the part of a clipped line that is painted can be addressed.
        let (visible, _) = clamp_editor_line(text);
        let text_x = (local_x - padding - gutter).max(0.0);
        (
            line,
            editor_column_at_x(visible, text_x, self.editor_char_width),
        )
    }

    /// Focus the text area and move the caret to the character under the
    /// pointer. Without this, typing after clicking a line would silently edit
    /// the previous caret position, which is usually somewhere off screen.
    pub(super) fn editor_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.editor_focus, cx);
        self.focus_editor_pending = false;
        // The plain editor scrolls through the virtualized list's base handle;
        // the diff view tracks `editor_scroll` directly.
        let (bounds, offset, content_height) = {
            let scroll = self.editor_lines_scroll.0.borrow();
            (
                scroll.base_handle.bounds(),
                scroll.base_handle.offset(),
                scroll
                    .last_item_size
                    .map(|size| f32::from(size.contents.height)),
            )
        };
        let local_x = f32::from(event.position.x - bounds.origin.x) - f32::from(offset.x);
        let local_y = f32::from(event.position.y - bounds.origin.y) - f32::from(offset.y);
        let padding = f32::from(self.ui_px(EDITOR_PADDING));
        let gutter = f32::from(self.ui_px(EDITOR_GUTTER));
        let fold_arrow = f32::from(self.ui_px(EDITOR_FOLD_ARROW_WIDTH));
        let (line, column) = self.editor_point_to_line_column(local_x, local_y, content_height);
        let (path, in_gutter, in_fold_arrow, foldable, marked, offset) = {
            let Some(file) = self.active_file() else {
                return;
            };
            if file.binary {
                return;
            }
            let path = file.path.clone();
            let in_gutter = local_x < padding + gutter;
            let in_fold_arrow = local_x >= padding && local_x < padding + fold_arrow;
            let foldable = file.diff.is_none() && self.editor_fold_model(file).is_foldable(line);
            // The Quick Diff marker and the fold chevron share the gutter;
            // the chevron owns its own strip.
            let marked = !in_fold_arrow
                && self
                    .quick_diff_marks
                    .get(&path)
                    .is_some_and(|marks| marks.iter().any(|mark| mark.line == line + 1));
            let offset = line_column_offset(&file.text, line, column);
            (path, in_gutter, in_fold_arrow, foldable, marked, offset)
        };
        if in_fold_arrow && foldable {
            self.toggle_editor_fold(line, cx);
            return;
        }
        // Clicking a Quick Diff marker in the gutter opens the file's diff.
        if in_gutter && marked {
            self.open_diff(&path, None, false, cx);
            return;
        }
        let shift = event.modifiers.shift;
        let click_count = event.click_count;
        let target = NavPosition { path, line, column };
        self.remember_position(&target);
        if let Some(file) = self.active_file_mut() {
            if click_count >= 3 {
                // Triple-click selects the whole logical line, newline
                // included, so the next Backspace removes it.
                let (start, end) = line_range(&file.text, offset);
                file.selection_anchor = Some(start);
                file.cursor = end;
            } else if click_count >= 2 {
                // Double-click selects the identifier under the pointer.
                let (start, end) = word_range(&file.text, offset);
                file.selection_anchor = Some(start);
                file.cursor = end;
            } else if shift {
                file.selection_anchor = Some(file.selection_anchor.unwrap_or(file.cursor));
                file.cursor = offset;
            } else {
                // Keep the press point as a drag anchor; mouse-up clears it if
                // the pointer never moved.
                file.selection_anchor = Some(offset);
                file.cursor = offset;
            }
        }
        cx.notify();
    }

    /// Extend the selection while the left button is held. `editor_mouse_down`
    /// sets the anchor; a drag that started outside the editor is ignored.
    pub(super) fn editor_mouse_drag(
        &mut self,
        event: &gpui::MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let Some(file) = self.active_file() else {
            return;
        };
        if file.binary {
            return;
        }
        let (bounds, offset, content_height) = {
            let scroll = self.editor_lines_scroll.0.borrow();
            (
                scroll.base_handle.bounds(),
                scroll.base_handle.offset(),
                scroll
                    .last_item_size
                    .map(|size| f32::from(size.contents.height)),
            )
        };
        let local_x = f32::from(event.position.x - bounds.origin.x) - f32::from(offset.x);
        let local_y = f32::from(event.position.y - bounds.origin.y) - f32::from(offset.y);
        let (line, column) = self.editor_point_to_line_column(local_x, local_y, content_height);
        if let Some(file) = self.active_file_mut() {
            if file.selection_anchor.is_none() {
                return;
            }
            file.cursor = line_column_offset(&file.text, line, column);
        }
        self.reveal_editor_cursor();
        cx.notify();
    }

    /// A press that never moved leaves an empty anchor; drop it so the next
    /// click or arrow key does not treat it as a selection.
    pub(super) fn editor_mouse_up(
        &mut self,
        _event: &gpui::MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(file) = self.active_file_mut()
            && file.selection_anchor == Some(file.cursor)
        {
            file.selection_anchor = None;
        }
        cx.notify();
    }

    /// Scroll the smallest amount that keeps the caret line visible.
    ///
    /// A caret that a programmatic move (find, undo) put inside a collapsed
    /// region unfolds the ranges hiding it first; the row index otherwise
    /// names a line the virtual list does not paint.
    pub(super) fn reveal_editor_cursor(&mut self) {
        let Some(file) = self.active_file() else {
            return;
        };
        // Diff rows are hunk-aligned, not one child per file line, so the
        // normal line-index scroll would jump to an unrelated row.
        if file.diff.is_some() {
            return;
        }
        let (line, _) = file.cursor_line_column();
        let folds = self.editor_fold_model(file);
        let unfold = if folds.line_is_hidden(line) {
            folds.folded_offsets_containing(line, &file.folded)
        } else {
            Vec::new()
        };
        if !unfold.is_empty()
            && let Some(file) = self.active_file_mut()
        {
            for offset in unfold {
                file.folded.remove(&offset);
            }
            file.fold_revision = file.fold_revision.wrapping_add(1);
        }
        let row = {
            let Some(file) = self.active_file() else {
                return;
            };
            self.editor_fold_model(file).row_for_line(line)
        };
        self.editor_lines_scroll
            .scroll_to_item(row, ScrollStrategy::Top);
    }

    pub(super) fn editor_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // An IME composition is never a gate on editing keys: the keys it owns
        // never reach the app (gpui-fast does not restore `VK_PROCESSKEY` on
        // Windows), so gating here only dropped Backspace/Delete/Enter/arrows
        // after a composition ended without a final update. Only a key the
        // platform is delivering as text is skipped — its text arrives through
        // WM_CHAR, and acting on it here would apply it twice.
        if event.prefer_character_input {
            return;
        }
        // Key repeat arrives as consecutive key-down events marked `is_held`.
        // Dropping them would make holding Backspace/arrows a no-op; printable
        // repeats still fall through to WM_CHAR, so they are not doubled.
        let keystroke = &event.keystroke;
        let ctrl = keystroke.modifiers.control || keystroke.modifiers.platform;
        if self.active_file().is_some_and(|file| file.diff.is_some()) {
            let key = keystroke.key.to_ascii_lowercase();
            if key == "f7" {
                self.diff_nav(if keystroke.modifiers.shift { -1 } else { 1 }, cx);
                cx.stop_propagation();
                return;
            }
            if keystroke.modifiers.alt && (key == "down" || key == "up") {
                self.diff_nav(if key == "down" { 1 } else { -1 }, cx);
                cx.stop_propagation();
                return;
            }
            // Ctrl+Z in a diff undoes the last hunk revert instead of the text
            // undo stack, which is empty for generated diff tabs.
            if ctrl && !keystroke.modifiers.shift && key == "z" {
                let undo_available = self
                    .active_file()
                    .and_then(|file| file.diff.as_ref())
                    .is_some_and(|view| {
                        let borrowed = view.borrow();
                        if borrowed.active_side == DiffSide::Old {
                            return false;
                        }
                        self.diff_revert_undo.as_ref().is_some_and(|undo| {
                            undo.matches(&borrowed.diff.path, borrowed.diff.staged)
                        })
                    });
                if undo_available {
                    self.diff_undo_revert(cx);
                    cx.stop_propagation();
                    return;
                }
            }
        }
        if keystroke.key == "escape" {
            // Escape clears a selection first; only a second press closes the
            // tab (or leaves fullscreen).
            if let Some(file) = self.active_file_mut()
                && file.selection_anchor.is_some()
            {
                file.selection_anchor = None;
                if let Some(view) = file.diff.as_ref() {
                    view.borrow_mut().selection = None;
                }
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if let Some(view) = self
                .active_file()
                .and_then(|file| file.diff.as_ref())
                .filter(|view| view.borrow().selection.is_some())
                .cloned()
            {
                view.borrow_mut().selection = None;
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if self.editor_fullscreen {
                self.editor_fullscreen = false;
                self.focus_editor_pending = true;
                cx.notify();
            } else {
                self.close_open_file(cx);
            }
            cx.stop_propagation();
            return;
        }
        if self.active_diff_side() == Some(DiffSide::Old) {
            if ctrl && !event.is_held && !keystroke.modifiers.shift {
                match keystroke.key.to_ascii_lowercase().as_str() {
                    "a" => self.editor_select_all(cx),
                    "c" => self.editor_copy(cx),
                    _ => {}
                }
            }
            cx.stop_propagation();
            return;
        }
        if ctrl && keystroke.key.eq_ignore_ascii_case("z") {
            if let Some(file) = self.active_file_mut() {
                if keystroke.modifiers.shift {
                    redo_edit(file);
                } else {
                    undo_edit(file);
                }
            }
            self.reveal_editor_cursor();
            cx.notify();
            self.schedule_after_edit(cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && keystroke.key.eq_ignore_ascii_case("y") {
            if let Some(file) = self.active_file_mut() {
                redo_edit(file);
            }
            self.reveal_editor_cursor();
            cx.notify();
            self.schedule_after_edit(cx);
            cx.stop_propagation();
            return;
        }
        // Ctrl+Shift+[ collapses the region at the caret; Ctrl+Shift+] expands
        // it. Some layouts report the shifted bracket symbol, so both spellings
        // are accepted.
        if ctrl && keystroke.modifiers.shift && !event.is_held {
            match keystroke.key.as_str() {
                "[" | "{" => {
                    self.editor_fold_at_cursor(cx);
                    cx.stop_propagation();
                    return;
                }
                "]" | "}" => {
                    self.editor_unfold_at_cursor(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        if ctrl && !event.is_held && !keystroke.modifiers.shift {
            match keystroke.key.to_ascii_lowercase().as_str() {
                "a" => {
                    self.editor_select_all(cx);
                    cx.stop_propagation();
                    return;
                }
                "c" => {
                    self.editor_copy(cx);
                    cx.stop_propagation();
                    return;
                }
                "x" => {
                    self.editor_cut(cx);
                    cx.stop_propagation();
                    return;
                }
                "v" => {
                    self.editor_paste(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        if ctrl {
            cx.stop_propagation();
            return;
        }
        let shift = keystroke.modifiers.shift;
        // Up/down walk display rows, so a collapsed region is stepped over
        // rather than entered. Computed before the mutable file borrow.
        let fold_model = self
            .active_file()
            .filter(|file| file.diff.is_none())
            .map(|file| self.editor_fold_model(file));
        let Some(file) = self.active_file_mut() else {
            return;
        };
        if file.binary || file.read_only {
            return;
        }
        // Every path that replaces the buffer clamps the caret to a character
        // boundary; keep this handler safe even if a stale offset slipped in,
        // because it slices `text[..cursor]` directly.
        file.cursor = editor_floor_char_boundary(&file.text, file.cursor);
        if let Some(anchor) = file.selection_anchor {
            file.selection_anchor = Some(editor_floor_char_boundary(&file.text, anchor));
        }
        let key = keystroke.key.as_str();
        if matches!(key, "up" | "down")
            && let Some(model) = fold_model.as_ref()
        {
            let anchor_before = file.selection_anchor.unwrap_or(file.cursor);
            let (line, column) = file.cursor_line_column();
            let row = model.row_for_line(line);
            let target = if key == "down" {
                row + 1
            } else {
                row.saturating_sub(1)
            };
            if target < model.rows.len() && target != row {
                let target_line = model.rows[target];
                file.cursor = line_column_offset(&file.text, target_line, column);
            }
            file.selection_anchor = if shift { Some(anchor_before) } else { None };
            file.error = None;
            cx.notify();
            self.reveal_editor_cursor();
            self.schedule_after_edit(cx);
            cx.stop_propagation();
            return;
        }
        if !apply_editor_text_key(file, key, shift) {
            // Don't consume printable keys: the platform translates them into
            // WM_CHAR, which reaches the input handler (and IME).
            return;
        }
        // Left/right cross a folded region as if it were one character: step
        // to the nearest visible row instead of parking the caret in a hidden
        // line (nested folds included).
        if matches!(key, "left" | "right")
            && let Some(model) = fold_model.as_ref()
        {
            let (line, _) = file.cursor_line_column();
            if model.line_is_hidden(line) {
                file.cursor = if key == "right" {
                    let at = model.rows.partition_point(|&row| row <= line);
                    model.rows.get(at).map_or(file.text.len(), |&row| {
                        line_column_offset(&file.text, row, 0)
                    })
                } else {
                    let at = model.rows.partition_point(|&row| row < line);
                    at.checked_sub(1)
                        .and_then(|index| model.rows.get(index))
                        .map_or(0, |&row| line_column_offset(&file.text, row, usize::MAX))
                };
            }
        }
        file.error = None;
        cx.notify();
        self.reveal_editor_cursor();
        self.schedule_after_edit(cx);
        let _ = window;
        cx.stop_propagation();
    }

    fn editor_select_all(&mut self, cx: &mut Context<Self>) {
        // The Old side always, and a New side whose buffer is generated (a
        // staged or comparison diff has no working file): their text lives only
        // in the diff view, so the whole-side selection goes there.
        if let Some(side) = self.generated_diff_copy_side() {
            let Some(view) = self
                .active_file()
                .and_then(|file| file.diff.as_ref())
                .cloned()
            else {
                return;
            };
            let mut borrowed = view.borrow_mut();
            let lines = match side {
                DiffSide::Old => &borrowed.diff.old_lines,
                DiffSide::New => &borrowed.diff.new_lines,
            };
            let Some(last) = lines.len().checked_sub(1) else {
                return;
            };
            let column = lines[last].chars().count();
            borrowed.selection = Some(DiffTextSelection::new(
                side,
                DiffTextPosition::new(0, 0),
                DiffTextPosition::new(last, column),
            ));
            drop(borrowed);
            cx.notify();
            return;
        }
        if let Some(file) = self.active_file_mut() {
            if file.binary {
                return;
            }
            file.selection_anchor = Some(0);
            file.cursor = file.text.len();
            cx.notify();
        }
    }

    /// Copy the selection, or the current line when there is no selection.
    fn editor_copy(&mut self, cx: &mut Context<Self>) {
        if let Some(side) = self.generated_diff_copy_side() {
            let Some(view) = self
                .active_file()
                .and_then(|file| file.diff.as_ref())
                .cloned()
            else {
                return;
            };
            let borrowed = view.borrow();
            let lines = match side {
                DiffSide::Old => &borrowed.diff.old_lines,
                DiffSide::New => &borrowed.diff.new_lines,
            };
            let copied = diff_side_copy_text(borrowed.selection, side, lines);
            drop(borrowed);
            if let Some(copied) = copied {
                cx.write_to_clipboard(ClipboardItem::new_string(copied));
            }
            return;
        }
        let Some(file) = self.active_file() else {
            return;
        };
        let range = file.selection_range().unwrap_or_else(|| {
            let (start, end) = line_range(&file.text, file.cursor);
            start..end
        });
        if range.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(file.text[range].to_string()));
    }

    fn editor_cut(&mut self, cx: &mut Context<Self>) {
        if self.active_diff_side() == Some(DiffSide::Old) {
            return;
        }
        let Some(file) = self.active_file() else {
            return;
        };
        if file.binary || file.read_only {
            return;
        }
        let range = file.selection_range().unwrap_or_else(|| {
            let (start, end) = line_range(&file.text, file.cursor);
            start..end
        });
        if range.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            file.text[range.clone()].to_string(),
        ));
        if let Some(file) = self.active_file_mut() {
            replace_editor_text(file, range, "", true);
        }
        self.reveal_editor_cursor();
        self.schedule_after_edit(cx);
        cx.notify();
    }

    fn editor_paste(&mut self, cx: &mut Context<Self>) {
        if self.active_diff_side() == Some(DiffSide::Old) {
            return;
        }
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        if text.len() > EDITOR_MAX_PASTE_BYTES {
            self.error = Some(
                self.tr(
                    "The clipboard text is too large to paste into the editor (8 MB limit).",
                    "剪贴板文本过大，无法粘贴到编辑器（上限 8 MB）。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if text.is_empty() {
            return;
        }
        let Some(file) = self.active_file() else {
            return;
        };
        if file.binary || file.read_only {
            return;
        }
        let range = file.selection_range().unwrap_or(file.cursor..file.cursor);
        if let Some(file) = self.active_file_mut() {
            replace_editor_text(file, range, &text, true);
        }
        self.reveal_editor_cursor();
        self.schedule_after_edit(cx);
        cx.notify();
    }

    /// Resolve the byte range an IME update applies to, and the marked range
    /// it replaced.
    ///
    /// The range Windows reports wins; without one the composition's own mark
    /// is used, but only while it still describes the active buffer. The
    /// second value is the validated mark, so callers can tell a first update
    /// (`None`, record history) from a later one.
    pub(super) fn editor_ime_target(
        &mut self,
        range_utf16: Option<Range<usize>>,
    ) -> (Range<usize>, Option<Range<usize>>) {
        let mark = self.editor_ime_marked.take();
        let marked = match (mark, self.active_file()) {
            (Some(mark), Some(file)) => mark.range_in(file),
            _ => None,
        };
        let range = range_utf16
            .and_then(|range| {
                self.active_file().map(|file| {
                    editor_utf16_to_byte(&file.text, range.start)
                        ..editor_utf16_to_byte(&file.text, range.end)
                })
            })
            .or(marked.clone())
            .or_else(|| self.active_file().and_then(|file| file.selection_range()))
            .or_else(|| self.active_file().map(|file| file.cursor..file.cursor))
            .unwrap_or(0..0);
        (range, marked)
    }

    pub(super) fn editor_replace_ime_range(
        &mut self,
        range: Range<usize>,
        text: &str,
        record_history: bool,
    ) -> Option<Range<usize>> {
        if self.active_diff_side() == Some(DiffSide::Old) {
            return None;
        }
        let file = self.active_file_mut()?;
        if file.binary || file.read_only {
            return None;
        }
        Some(replace_editor_text(file, range, text, record_history))
    }

    pub(super) fn inline_edit_cell(&self, input: Entity<TextField>) -> AnyElement {
        // Start at the file name and fill the rest of the row, matching VS
        // Code's inline tree editor.
        div()
            .flex_1()
            .min_w(px(0.0))
            .child(div().w_full().min_w(px(0.0)).child(input))
            .into_any_element()
    }

    /// Measure the code font once per family and editor text size. These
    /// metrics are shared by all editor lines, the diff hit test and the
    /// virtual list's row width.
    pub(super) fn refresh_editor_metrics(&mut self, window: &Window) {
        // Editor rows render at `text_xs` (0.75 rem), so the measured cell
        // follows the window's interface scale instead of a fixed 12 px.
        let font_size = window.rem_size() * 0.75;
        let key = (self.terminal_font.clone(), f32::from(font_size).to_bits());
        if self.editor_metrics_key.as_ref() == Some(&key) {
            return;
        }
        let font = crate::fonts::code_font(self.terminal_font.clone());
        let (char_width, line_height) = crate::ui::terminal::metrics(window, &font, font_size);
        self.editor_char_width = f32::from(char_width).max(1.0);
        // Never let a short font metric collapse the row below the historical
        // minimum, which also scales with the interface font.
        let min_line_height =
            f32::from(window.rem_size()) * (EDITOR_LINE_HEIGHT / cob_config::UI_REM_BASE);
        self.editor_line_height = f32::from(line_height).max(min_line_height);
        self.editor_metrics_key = Some(key);
    }

    /// Build one fixed-height row of the virtualized plain-text editor.
    /// `uniform_list` only asks for the visible slice, so this stays cheap even
    /// for a buffer at the 100,000-line cap. `fold` is `Some((folded,
    /// hidden_lines))` only for a line that owns a fold range.
    #[allow(clippy::too_many_arguments)]
    fn editor_line_element(
        &self,
        file: &OpenFile,
        index: usize,
        range: &Range<usize>,
        cursor_line: usize,
        current_match: Option<&Range<usize>>,
        min_row_width: f32,
        fold: Option<(bool, usize)>,
    ) -> AnyElement {
        let raw_line = &file.text[range.clone()];
        let (line, clipped) = clamp_editor_line(raw_line);
        let line_len = line.len();
        let active = index == cursor_line;
        let line_no = (index + 1).to_string();
        let selection = file.selection_range();
        let selected = selection
            .as_ref()
            .and_then(|selection| line_selection(range, selection));
        // A selection that reaches past this line's newline paints a small
        // block, so selecting empty lines is visible too.
        let newline_selected = selection.as_ref().is_some_and(|selection| {
            range.end < file.text.len() && selection.start <= range.end && selection.end > range.end
        });
        let mut overlays: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        if self.find.open {
            // Matches are sorted by start, so only the runs that can touch
            // this line are visited. Scanning every match per painted line
            // made a highlighted buffer O(visible lines × matches).
            let from = self
                .find
                .matches
                .partition_point(|found| found.start < range.start);
            for found in &self.find.matches[from..] {
                if found.start >= range.end {
                    break;
                }
                if found.end <= range.end {
                    // `StyledText` requires sorted, disjoint runs. A find match
                    // under the selection would overlap it, so the selection
                    // background wins there.
                    if let Some(selection) = selection.as_ref()
                        && found.start < selection.end
                        && selection.start < found.end
                    {
                        continue;
                    }
                    overlays.push((
                        found.start - range.start..found.end - range.start,
                        crate::find::highlight(&self.theme, Some(found) == current_match),
                    ));
                }
            }
        }
        if let Some(selected) = selected {
            overlays.push((selected, selection_highlight(&self.theme)));
        }
        // A clipped line only paints the part it lays out; ranges that reach
        // past the cut would make `StyledText` index outside the string.
        for (overlay, _) in &mut overlays {
            overlay.start = overlay.start.min(line_len);
            overlay.end = overlay.end.min(line_len);
        }
        overlays.retain(|(overlay, _)| !overlay.is_empty());
        overlays.sort_by_key(|(range, _)| range.start);
        // Token colours: the scanner is line-at-a-time and sees only the
        // visible slice of the virtual list, so this stays cheap even near the
        // 5000-line render cap.
        let mut tokens: Vec<(Range<usize>, HighlightStyle)> =
            crate::syntax::Lang::from_path(&file.path)
                .map(|lang| crate::syntax::scan_line(line, lang))
                .unwrap_or_default()
                .into_iter()
                .map(|(range, token)| {
                    (
                        range,
                        HighlightStyle {
                            color: Some(Hsla::from(rgb(self.theme.syntax().get(token)))),
                            ..Default::default()
                        },
                    )
                })
                .collect();
        for (token, _) in &mut tokens {
            token.start = token.start.min(line_len);
            token.end = token.end.min(line_len);
        }
        tokens.retain(|(token, _)| !token.is_empty());
        let highlights = merge_editor_highlights(tokens, overlays);
        // Marks are stored sorted and deduped by line.
        let quick_diff = self.quick_diff_marks.get(&file.path).and_then(|marks| {
            let at = marks.partition_point(|mark| mark.line < index + 1);
            marks
                .get(at)
                .filter(|mark| mark.line == index + 1)
                .map(|mark| mark.kind)
        });
        // The chevron occupies its own fixed strip; `editor_mouse_down` uses
        // the same width to decide whether the click toggles the fold.
        let (chevron, chevron_color) = match fold {
            Some((true, _)) => ("▸", self.theme.accent),
            Some((false, _)) => ("▾", self.theme.muted),
            None => (" ", self.theme.dim),
        };
        let gutter = div()
            .w(self.ui_px(EDITOR_GUTTER))
            .flex_shrink_0()
            .pr_2()
            .flex()
            .items_center()
            .justify_between()
            .text_xs()
            .text_color(rgba(self.theme.dim))
            .child(
                div()
                    .w(self.ui_px(EDITOR_FOLD_ARROW_WIDTH))
                    .flex_shrink_0()
                    .text_color(rgba(chevron_color))
                    .child(chevron),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .child({
                        let mut marker =
                            div().w(px(3.0)).h(crate::ui::ui_size(14.0)).flex_shrink_0();
                        if let Some(kind) = quick_diff {
                            marker = marker.bg(rgba(match kind {
                                QuickDiffKind::Added => self.theme.info,
                                QuickDiffKind::Modified => self.theme.warn,
                                QuickDiffKind::Deleted => self.theme.danger,
                            }));
                        }
                        marker
                    })
                    .child(line_no),
            );
        // Indentation guides: one hairline per two leading spaces, the width
        // the Tab key inserts. They are absolutely positioned siblings of the
        // text, so they take no part in layout or hit testing.
        let indent_levels = indent_guide_levels(line);
        let mut text = div()
            .relative()
            .flex()
            .text_xs()
            .text_color(rgba(if active {
                self.theme.text
            } else {
                self.theme.text_secondary
            }))
            .whitespace_nowrap();
        for level in 1..=indent_levels {
            text = text.child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(level as f32 * 2.0 * self.editor_char_width))
                    .w(px(1.0))
                    .h(px(self.editor_line_height))
                    .bg(rgba(self.theme.border_soft)),
            );
        }
        if highlights.is_empty() {
            text = text.child(if clipped {
                format!("{line}…")
            } else {
                line.to_string()
            });
        } else {
            text = text.child(StyledText::new(line.to_string()).with_highlights(highlights));
            if clipped {
                text = text.child(div().text_color(rgba(self.theme.dim)).child("…"));
            }
        }
        // A folded line keeps its own text and says how much it hides.
        if let Some((true, hidden)) = fold {
            text = text.child(
                div()
                    .text_color(rgba(self.theme.dim))
                    .child(format!("  … {hidden}")),
            );
        }
        if newline_selected {
            text = text.child(
                div()
                    .w(px(6.0))
                    .h(crate::ui::ui_size(15.0))
                    .bg(rgba(self.theme.selection())),
            );
        }
        if active {
            let (_, cursor_col) = file.cursor_line_column();
            let cursor_byte = line
                .char_indices()
                .nth(cursor_col)
                .map(|(offset, _)| offset)
                .unwrap_or(line.len());
            // The caret is painted over the line at its cell offset instead of
            // being laid out between two text runs: characters after it keep
            // their exact position, and the click mapping in
            // `editor_point_to_line_column` counts the same cells.
            let cursor_x = editor_cell_width(&line[..cursor_byte]) as f32 * self.editor_char_width;
            text = text.child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(cursor_x))
                    .w(px(2.0))
                    .h(crate::ui::ui_size(15.0))
                    .bg(rgba(self.theme.accent)),
            );
        }
        div()
            .flex()
            .h(px(self.editor_line_height))
            .min_w(px(min_row_width))
            .child(gutter)
            .child(text)
            .into_any_element()
    }

    pub(super) fn render_editor_fullscreen(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // A fullscreen editor covers the live panes, and GPUI can only blur
        // the desktop behind the window, not the app content. It therefore
        // stays opaque even when the editor surface is frosted; matching the
        // content-plane colour keeps the switch from looking like a jump to a
        // different theme.
        let fullscreen_bg = if self.editor_surface().is_some() {
            rgba(self.theme.editor_bg)
        } else {
            rgba(self.theme.bg)
        };
        div()
            .id("editor-fullscreen-panel")
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(fullscreen_bg)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, cx| {
                    window.focus(&this.editor_focus, cx);
                    this.focus_editor_pending = false;
                }),
            )
            .child(self.render_editor(window, cx))
            .into_any_element()
    }

    pub(super) fn render_editor_panel(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let viewport_width = logical_window_size(window).0;
        let width = self.editor_panel_width(viewport_width);

        let splitter_group = SharedString::from("editor-splitter");
        div()
            .relative()
            .h_full()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .child(
                div()
                    .relative()
                    .w(px(SPLITTER_WIDTH))
                    .h_full()
                    .flex_shrink_0()
                    // The seam fills its 1px layout column, and its base is
                    // painted one pixel wider on both sides: GPUI can leave a
                    // one-device-pixel crack between adjacent flex items at
                    // fractional scaling, and the window is composited over the
                    // desktop while the material is on. The well (before this
                    // seam) and the editor panel (after it) hide the overlap.
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left(px(-SPLITTER_WIDTH))
                            .w(px(SPLITTER_WIDTH * 3.0))
                            .h_full()
                            .bg(self.splitter_bg()),
                    ),
            )
            .child(
                div()
                    .id("editor-panel")
                    .w(px(width))
                    .min_w(px(0.0))
                    .max_w(px(width))
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .bg(self.editor_surface_bg(self.theme.editor_bg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, window, cx| {
                            window.focus(&this.editor_focus, cx);
                            this.focus_editor_pending = false;
                        }),
                    )
                    .child(self.render_editor(window, cx)),
            )
            .child(
                // The grab area extends into the editor panel, away from the
                // terminal scrollbar at the pane's right edge.
                div()
                    .id("editor-resizer")
                    // Overlaps the editor panel; block clicks from reaching
                    // the text underneath.
                    .occlude()
                    .group(splitter_group.clone())
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(SPLITTER_GRAB_WIDTH))
                    .h_full()
                    .cursor(CursorStyle::ResizeLeftRight)
                    .on_drag(EditorResizeDrag, |_, _, _, cx| cx.new(|_| DragGhost))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.save_settings();
                            cx.notify();
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.save_settings();
                            cx.notify();
                        }),
                    )
                    .child(
                        kit::vline(&self.theme, splitter_group)
                            .absolute()
                            .top_0()
                            .left_0(),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_editor(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // Borrow, never clone: an `OpenFile` owns the buffer and up to 100
        // undo snapshots of it, so cloning one per frame copies the whole
        // editing history.
        let Some(file) = self.active_file() else {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgba(self.theme.muted))
                .child(self.tr("No file open", "未打开文件"))
                .into_any_element();
        };
        let editor_focus = self.editor_focus.clone();
        let editor_entity = cx.entity();
        let image_metrics = Rc::new(Cell::new(ImageViewerMetrics::default()));
        let dirty = file.dirty();
        let mut editor_tabs = Vec::new();
        for (index, tab) in self.editors.iter().enumerate() {
            let active = index == self.active_editor;
            let label = editor_tab_label(tab);
            let modified = tab.dirty();
            let close_index = index;
            let menu_path = tab.path.clone();
            editor_tabs.push(
                kit::editor_tab(
                    div().id(SharedString::from(format!("editor-tab-{index}"))),
                    &self.theme,
                    active,
                )
                .px_2()
                .gap_1()
                // Keep the natural width so a full strip overflows (and
                // scrolls) instead of squeezing every tab down.
                .flex_shrink_0()
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_context_menu(
                            ContextMenuTarget::EditorTab(menu_path.clone()),
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            window,
                            cx,
                        );
                    }),
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, _window, cx| {
                    if let Some(target) = this.position_of(index) {
                        this.remember_position(&target);
                    }
                    this.active_editor = index;
                    this.remote_editor_check_now(cx);
                    if let ClickEvent::Mouse(event) = event
                        && event.down.click_count >= 2
                        && let Some(file) = this.editors.get_mut(index)
                    {
                        file.tab_preview = false;
                    }
                    this.focus_editor_pending = true;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(if active {
                            self.theme.text
                        } else if tab.tab_preview {
                            self.theme.dim
                        } else {
                            self.theme.muted
                        }))
                        .child(label),
                )
                .when(modified, |this| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(rgba(self.theme.accent))
                            .child("●"),
                    )
                })
                .child(
                    kit::tab_close(
                        div().id(SharedString::from(format!("editor-tab-close-{index}"))),
                        &self.theme,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.close_editor_at(close_index, cx);
                    }))
                    .child("×"),
                )
                .into_any_element(),
            );
        }
        let tabs = div()
            // Same height as the shell's tab bar so both strips share one rule
            // across the seam with the pane column.
            .h(px(TOP_BAR_HEIGHT))
            .w_full()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .overflow_hidden()
            .relative()
            .child(
                div()
                    .id("editor-tabs-scroll")
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .flex()
                    .items_center()
                    .overflow_x_scroll()
                    .track_scroll(&self.editor_tabs_scroll)
                    .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _window, cx| {
                        // A vertical wheel over the tab strip scrolls it
                        // sideways, like VS Code; horizontal deltas work too.
                        let delta = event.delta.pixel_delta(px(20.0));
                        let handle = &this.editor_tabs_scroll;
                        let offset = handle.offset();
                        let max_x = f32::from(handle.max_offset().x);
                        let next = (f32::from(offset.x) + f32::from(delta.x) + f32::from(delta.y))
                            .clamp(-max_x, 0.0);
                        handle.set_offset(Point {
                            x: px(next),
                            y: px(0.0),
                        });
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .children(editor_tabs),
            )
            .child(
                kit::icon_button(div(), &self.theme)
                    .id("editor-tabs-menu")
                    .h_full()
                    .px_2()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_context_menu(
                                ContextMenuTarget::EditorTabList,
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                window,
                                cx,
                            );
                        }),
                    )
                    .child("▾"),
            )
            // The rule spans the whole strip (not just the menu button) so it
            // continues the shell tab bar's line across the seam.
            .child(self.chrome_rule(self.theme.border));

        // Side-by-side Git diffs get their own header and body. The working
        // tree side is editable; the header and the index side stay read-only.
        if let Some(view) = file.diff.clone() {
            let body = self.render_diff_body(&view, file, window, cx);
            return div()
                .relative()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .overflow_hidden()
                // Registered behind the rows so it owns text/IME input without
                // swallowing the mouse clicks that place the diff caret.
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, (), window, cx| {
                            window.handle_input(
                                &editor_focus,
                                ElementInputHandler::new(bounds, editor_entity.clone()),
                                cx,
                            );
                        },
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
                .child(tabs)
                .child(self.render_diff_header(file, &view, cx))
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h(px(0.0))
                        .flex()
                        .flex_col()
                        .child(body)
                        .when(self.find.open, |this| this.child(self.render_find_bar(cx))),
                )
                .into_any_element();
        }

        let image_controls = if file.image {
            Some(self.image_zoom_controls(&image_metrics, cx))
        } else {
            None
        };
        let header = div()
            .px_2()
            .py_1()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(rgba(self.theme.border))
            // The tab already names the file, so the header only keeps the
            // metadata and actions. The flexible slot still pushes them to
            // the right edge.
            .child(div().flex_1())
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .child(format!(
                        "{} · {} B · {} · {} · {}",
                        file.language,
                        file.size,
                        file.encoding.label(),
                        match file.eol {
                            LineEnding::Lf => "LF",
                            LineEnding::Crlf => "CRLF",
                            LineEnding::Cr => "CR",
                        },
                        if file.read_only {
                            self.tr("read-only", "只读")
                        } else if file.conflict.is_some() {
                            self.tr("conflict", "有冲突")
                        } else if file.saving {
                            self.tr("saving…", "保存中…")
                        } else if dirty {
                            self.tr("unsaved", "未保存")
                        } else {
                            self.tr("saved", "已保存")
                        }
                    )),
            )
            .children(image_controls)
            .when(self.editors.iter().any(|file| file.dirty()), |this| {
                this.child(
                    kit::button(
                        div().id("editor-save-all"),
                        &self.theme,
                        kit::ButtonKind::Accent,
                        kit::ButtonSize::Compact,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.save_all_open_files(cx);
                    }))
                    .child(self.tr("Save All", "全部保存")),
                )
            })
            .when(
                file.language == "json" && !file.binary && !file.read_only,
                |this| {
                    this.child(
                        kit::button(
                            div().id("editor-format-json"),
                            &self.theme,
                            kit::ButtonKind::Accent,
                            kit::ButtonSize::Compact,
                        )
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.format_json_document(cx);
                        }))
                        .child(self.tr("Format JSON", "格式化 JSON")),
                    )
                },
            )
            .when(file.language == "markdown" && !file.binary, |this| {
                this.child(
                    kit::button(
                        div().id("editor-preview-toggle"),
                        &self.theme,
                        kit::ButtonKind::Accent,
                        kit::ButtonSize::Compact,
                    )
                    .text_color(rgba(if file.preview {
                        self.theme.accent
                    } else {
                        self.theme.muted
                    }))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.toggle_markdown_preview(cx);
                    }))
                    .child(if file.preview {
                        self.tr("Edit", "编辑")
                    } else {
                        self.tr("Preview", "预览")
                    }),
                )
            })
            .child(
                kit::button(
                    div().id("editor-fullscreen"),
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
                        .id("close-file")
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
            );

        let body = if file.binary {
            if file.image {
                match file.image_limit {
                    Some(limit) => self.render_image_limit(limit),
                    None => self.render_image_viewer(file, &image_metrics, cx),
                }
            } else {
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(rgba(self.theme.muted))
                    .child(format!(
                        "binary file · {} B · {}",
                        file.size,
                        display_path(&file.abs_path)
                    ))
                    .into_any_element()
            }
        } else if file.preview {
            self.render_markdown_preview(file)
        } else {
            let lines = self.editor_line_index(file);
            let folds = self.editor_fold_model(file);
            // The virtual list paints visible rows, which is fewer than the
            // buffer's lines after a fold. The cap banner still reports buffer
            // lines, because folding hides lines without truncating them.
            let buffer_lines = lines.len();
            let line_count = folds.rows.len();
            let hidden_lines = lines.hidden_lines;
            let total_lines = buffer_lines + hidden_lines;
            let min_row_width =
                EDITOR_GUTTER * self.ui_scale() + lines.max_columns as f32 * self.editor_char_width;
            let overview_scrollbar = self.render_editor_scrollbar(
                EditorScrollbarTarget::Editor,
                EditorScrollbarAxis::Vertical,
                self.editor_overview_marks(file),
                cx,
            );
            let horizontal_scrollbar = self.render_editor_scrollbar(
                EditorScrollbarTarget::Editor,
                EditorScrollbarAxis::Horizontal,
                Vec::new(),
                cx,
            );
            let processor = cx.processor(move |this, range: Range<usize>, _window, _cx| {
                let mut items = Vec::with_capacity(range.len());
                let Some(file) = this.active_file() else {
                    return items;
                };
                // The caret's line comes from the cached line index: scanning
                // the buffer for every paint was O(cursor offset) per frame.
                let cursor_line = lines.line_of(file.cursor);
                let current_match = this
                    .find
                    .index
                    .and_then(|index| this.find.matches.get(index));
                for row in range {
                    let Some(&index) = folds.rows.get(row) else {
                        continue;
                    };
                    let Some(line_range) = lines.ranges.get(index) else {
                        continue;
                    };
                    // A foldable line owns a chevron; a folded one paints a
                    // placeholder instead of the hidden lines.
                    let fold = folds
                        .range_for(index)
                        .map(|range| (folds.is_folded(index, &file.folded), range.end - index));
                    items.push(this.editor_line_element(
                        file,
                        index,
                        line_range,
                        cursor_line,
                        current_match,
                        min_row_width,
                        fold,
                    ));
                }
                items
            });
            div()
                .id("editor-body")
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .font(crate::fonts::code_font(self.terminal_font.clone()))
                .cursor(CursorStyle::IBeam)
                .track_focus(&self.editor_focus)
                .on_mouse_down(MouseButton::Left, cx.listener(Self::editor_mouse_down))
                .on_mouse_move(cx.listener(Self::editor_mouse_drag))
                .on_mouse_up(MouseButton::Left, cx.listener(Self::editor_mouse_up))
                .on_key_down(cx.listener(Self::editor_key))
                .when(hidden_lines > 0, |this| {
                    this.child(
                        div()
                            .px_2()
                            .py_1()
                            .text_xs()
                            .text_color(rgba(self.theme.warn))
                            .bg(rgba(self.theme.warn_bg))
                            .child(format!(
                                "{} {buffer_lines} / {total_lines} {}",
                                self.tr("Showing the first", "仅显示前"),
                                self.tr(
                                    "lines; rendering is capped for very large files.",
                                    "行；超大文件会限制编辑器渲染。"
                                )
                            )),
                    )
                })
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .w_full()
                        .min_h(px(0.0))
                        .child(
                            uniform_list("editor-lines", line_count, processor)
                                .size_full()
                                .p_2()
                                .with_horizontal_sizing_behavior(
                                    ListHorizontalSizingBehavior::Unconstrained,
                                )
                                .track_scroll(&self.editor_lines_scroll),
                        )
                        .child(overview_scrollbar)
                        .child(horizontal_scrollbar),
                )
                .into_any_element()
        };

        div()
            .relative()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(file.truncated, |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgba(self.theme.warn))
                        .child(self.tr(
                            "file is larger than 5 MB; showing the first 5 MB",
                            "文件超过 5 MB，仅显示前 5 MB",
                        )),
                )
            })
            .child(tabs)
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .child(body)
                    .when(self.find.open, |this| this.child(self.render_find_bar(cx))),
            )
            .when(file.error.is_some(), |this| {
                this.child(
                    div()
                        .p_2()
                        .bg(rgba(self.theme.danger_bg))
                        .text_xs()
                        .text_color(rgba(self.theme.danger_text))
                        .child(file.error.clone().unwrap_or_default()),
                )
            })
            .when(file.conflict.is_some(), |this| {
                let conflict = file.conflict.clone().unwrap_or(ConflictState {
                    current_etag: String::new(),
                    mtime: 0,
                    size: 0,
                });
                this.child(
                    div()
                        .p_2()
                        .border_t_1()
                        .border_color(rgba(self.theme.border))
                        .flex()
                        .items_center()
                        .gap_2()
                        .bg(rgba(self.theme.warn_bg))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgba(self.theme.warn))
                                .child(format!(
                                    "changed on disk ({} B, mtime {}, etag {})",
                                    conflict.size, conflict.mtime, conflict.current_etag
                                )),
                        )
                        .child(
                            kit::button(
                                div().id("conflict-reload"),
                                &self.theme,
                                kit::ButtonKind::Accent,
                                kit::ButtonSize::Compact,
                            )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.reload_active_file(cx);
                                cx.notify();
                            }))
                            .child(self.tr("Reload", "重新加载")),
                        )
                        .child(
                            kit::button(
                                div().id("conflict-force"),
                                &self.theme,
                                kit::ButtonKind::Danger,
                                kit::ButtonSize::Compact,
                            )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.save_open_file(true, cx);
                            }))
                            .child(self.tr("Force", "强制")),
                        ),
                )
            })
            .when(file.external_change.is_some() || file.orphan, |this| {
                let deleted = file.orphan;
                let message = if deleted {
                    self.tr(
                        "This file was deleted on disk. The buffer is kept.",
                        "文件已在磁盘上删除，缓冲区仍保留。",
                    )
                } else {
                    self.tr(
                        "This file changed on disk. Reload or keep your edits.",
                        "文件已在磁盘上修改；可重新加载或保留当前编辑。",
                    )
                };
                this.child(
                    div()
                        .p_2()
                        .border_t_1()
                        .border_color(rgba(self.theme.border))
                        .flex()
                        .items_center()
                        .gap_2()
                        .bg(rgba(self.theme.warn_bg))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgba(self.theme.warn))
                                .child(message),
                        )
                        .when(!deleted, |this| {
                            this.child(
                                kit::button(
                                    div().id("external-reload"),
                                    &self.theme,
                                    kit::ButtonKind::Accent,
                                    kit::ButtonSize::Compact,
                                )
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.reload_active_from_disk(cx);
                                }))
                                .child(self.tr("Reload", "重新加载")),
                            )
                        })
                        .child(
                            kit::button(
                                div().id("external-keep"),
                                &self.theme,
                                kit::ButtonKind::Accent,
                                kit::ButtonSize::Compact,
                            )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                if let Some(file) = this.active_file_mut() {
                                    file.external_change = None;
                                }
                                cx.notify();
                            }))
                            .child(self.tr("Keep", "保留")),
                        )
                        .child(
                            kit::button(
                                div().id("external-save"),
                                &self.theme,
                                kit::ButtonKind::Danger,
                                kit::ButtonSize::Compact,
                            )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.save_open_file(true, cx);
                            }))
                            .child(self.tr("Overwrite", "覆盖保存")),
                        ),
                )
            })
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        window.handle_input(
                            &editor_focus,
                            ElementInputHandler::new(bounds, editor_entity.clone()),
                            cx,
                        );
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .into_any_element()
    }

    pub(super) fn active_file(&self) -> Option<&OpenFile> {
        self.editors.get(self.active_editor)
    }

    pub(super) fn active_file_mut(&mut self) -> Option<&mut OpenFile> {
        self.editors.get_mut(self.active_editor)
    }

    /// Reserve the ticket an async editor load must match to activate its tab.
    fn begin_editor_open(&mut self) -> u64 {
        self.editor_open_seq = self.editor_open_seq.wrapping_add(1);
        self.editor_open_seq
    }

    pub(super) fn set_active_file(
        &mut self,
        file: OpenFile,
        preview: bool,
        cx: &mut Context<Self>,
    ) {
        self.reveal_editor_drawer();
        self.set_active_file_inner(file, preview, false, cx);
    }

    /// Replace the tab even when it has unsaved edits. Only the explicit
    /// reload actions (the conflict banner's Reload and the external-change
    /// banner) may use this: the user asked to discard the buffer there.
    pub(super) fn replace_active_file(
        &mut self,
        file: OpenFile,
        preview: bool,
        cx: &mut Context<Self>,
    ) {
        self.set_active_file_inner(file, preview, true, cx);
    }

    fn set_active_file_inner(
        &mut self,
        mut file: OpenFile,
        preview: bool,
        replace_dirty: bool,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.settings.editor.auto_save, AutoSaveMode::OnFocusChange) {
            let previous = self.active_editor;
            if self
                .editors
                .get(previous)
                .is_some_and(|existing| existing.dirty())
            {
                let _ = self.save_file_at(previous, false, cx);
            }
        }
        file.tab_preview = preview;
        if let Some(index) = self
            .editors
            .iter()
            .position(|existing| existing.path == file.path)
        {
            // Opening the same path again (a tree click, Alt+Left, or a late
            // async load) must not replace a buffer with unsaved edits. The
            // only exception is identical text: then there is nothing to lose
            // and the tab's saved/encoding metadata can be refreshed.
            if !replace_dirty && !may_replace_editor(&self.editors[index], &file) {
                self.active_editor = index;
                self.focus_editor_pending = true;
                return;
            }
            self.editors[index] = file;
            self.active_editor = index;
        } else if preview
            && let Some(index) = self
                .editors
                .iter()
                .position(|existing| existing.tab_preview && !existing.dirty())
        {
            // A preview tab is a single reusable slot, like VS Code's.
            self.editors[index] = file;
            self.active_editor = index;
        } else {
            self.editors.push(file);
            self.active_editor = self.editors.len() - 1;
        }
        self.focus_editor_pending = true;
        // A new/reloaded `OpenFile` can reuse the same path and version number,
        // so drop the cached line index and fold model instead of trusting the
        // key alone.
        *self.editor_lines_cache.borrow_mut() = None;
        *self.editor_folds_cache.borrow_mut() = None;
        // Diff tabs scroll their own container; plain tabs use the virtualized
        // line list.
        if self.editors[self.active_editor].diff.is_some() {
            self.diff_scroll.scroll_to_item(0, ScrollStrategy::Top);
        } else {
            self.editor_lines_scroll
                .scroll_to_item(0, ScrollStrategy::Top);
        }
        self.refresh_quick_diff(cx);
    }

    /// Activate an editor tab by index and scroll it into view. Used by the
    /// overflow list, where the chosen tab may sit outside the visible strip.
    pub(super) fn activate_editor(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.editors.len() {
            return;
        }
        if let Some(target) = self.position_of(index) {
            self.remember_position(&target);
        }
        self.active_editor = index;
        self.focus_editor_pending = true;
        self.reveal_editor_drawer();
        self.reveal_editor_tab(index);
        self.remote_editor_check_now(cx);
        cx.notify();
    }

    /// Workspace-relative and absolute paths for an editor tab, when it has a
    /// file behind it. Diff tabs resolve their underlying file; generated
    /// commit views do not.
    pub(super) fn editor_tab_paths(&self, path: &str) -> Option<(String, String)> {
        let file = self.editors.iter().find(|file| file.path == path)?;
        if file
            .diff
            .as_ref()
            .is_some_and(|view| view.borrow().diff.is_comparison)
        {
            return None;
        }
        let relative = if let Some(save_path) = file.save_path.as_ref() {
            save_path.clone()
        } else if let Some(rest) = file.path.strip_prefix("diff (staged): ") {
            rest.to_string()
        } else if let Some(rest) = file.path.strip_prefix("diff: ") {
            rest.to_string()
        } else if !file.abs_path.as_os_str().is_empty() {
            file.path.clone()
        } else {
            return None;
        };
        // A remote tab keeps its real root on the SFTP handle or, for staged
        // diffs, on the diff view; `abs_path` is only a local cache then.
        let remote_root = file
            .remote
            .as_ref()
            .map(|fs| fs.root().to_string())
            .or_else(|| {
                file.diff.as_ref().and_then(|view| {
                    let borrowed = view.borrow();
                    borrowed.remote.as_ref().map(|remote| remote.root.clone())
                })
            });
        let absolute = match remote_root {
            Some(root) => format!("{}/{}", root.trim_end_matches('/'), relative),
            None => self
                .workspaces
                .active_local_root()
                .map(|root| root.join(&relative).display().to_string())
                .unwrap_or_else(|| relative.clone()),
        };
        Some((relative, absolute))
    }

    /// Copy an editor tab's absolute or workspace-relative path.
    pub(super) fn copy_editor_tab_path(
        &mut self,
        path: &str,
        relative: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((relative_path, absolute)) = self.editor_tab_paths(path) else {
            return;
        };
        let text = if relative { relative_path } else { absolute };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// Reveal the tab's file in the FILES panel.
    pub(super) fn reveal_editor_tab_in_explorer(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some((relative, _)) = self.editor_tab_paths(path) else {
            return;
        };
        self.show_dock = true;
        self.dock_tab = DockTab::Files;
        self.reveal_path(&relative, cx);
        cx.notify();
    }

    /// Pin a preview tab so the next single-click open does not replace it.
    pub(super) fn keep_editor_tab_open(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(file) = self.editors.iter_mut().find(|file| file.path == path) {
            file.tab_preview = false;
        }
        cx.notify();
    }

    /// Close tabs relative to `path`: only this tab, the others, or one side.
    pub(super) fn close_editor_scope(
        &mut self,
        path: &str,
        scope: EditorCloseScope,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.editors.iter().position(|file| file.path == path) else {
            return;
        };
        let len = self.editors.len();
        let targets = editor_close_targets(len, target, scope, |index| self.editors[index].dirty());
        // Remove from the back so earlier indices stay valid. A failed save
        // keeps that tab open, which is why the loop does not assume success.
        for index in targets.into_iter().rev() {
            self.close_editor_at(index, cx);
        }
        if let Some(index) = self.editors.iter().position(|file| file.path == path) {
            self.active_editor = index;
            self.reveal_editor_tab(index);
        }
        cx.notify();
    }

    /// Scroll the tab strip just enough to show `index`.
    fn reveal_editor_tab(&self, index: usize) {
        let handle = &self.editor_tabs_scroll;
        let Some(item) = handle.bounds_for_item(index) else {
            return;
        };
        let view = handle.bounds();
        let offset = handle.offset();
        let max_x = f32::from(handle.max_offset().x);
        let left = f32::from(item.left()) + f32::from(offset.x);
        let right = f32::from(item.right()) + f32::from(offset.x);
        let view_left = f32::from(view.left());
        let view_right = f32::from(view.right());
        let mut next = f32::from(offset.x);
        if left < view_left {
            next += view_left - left;
        } else if right > view_right {
            next -= right - view_right;
        } else {
            return;
        }
        handle.set_offset(Point {
            x: px(next.clamp(-max_x, 0.0)),
            y: px(0.0),
        });
    }

    /// Discard the buffer and load the file again from disk (the conflict
    /// banner's Reload). Diff tabs rebuild from git so the diff stays a diff,
    /// and remote tabs go through SFTP instead of the local filesystem.
    pub(super) fn reload_active_file(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.active_file() else {
            return;
        };
        let path = file.path.clone();
        let target = file.save_path.clone().unwrap_or_else(|| path.clone());
        let diff = file.diff.as_ref().map(|view| view.borrow().diff.staged);
        if let Some(staged) = diff {
            let orig = self
                .active_file()
                .and_then(|file| file.diff.as_ref())
                .and_then(|view| view.borrow().orig_path.clone());
            // The tab is already open; a background refresh must not steal
            // focus if the user moves on while the remote read is in flight.
            self.load_diff_inner(&target, orig.as_deref(), staged, None, None, cx);
            return;
        }
        let remote = file.remote.clone();
        let Some(service) = self.files_service_for(remote.clone()) else {
            return;
        };
        match service.read_file(&target) {
            FsReply::Ready(result) => {
                self.apply_conflict_reload(result, remote, &path, cx);
            }
            FsReply::Pending(rx) => {
                cx.spawn(async move |this, cx| {
                    let Ok(result) = rx.recv().await else {
                        return;
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.apply_conflict_reload(result, remote, &path, cx);
                    });
                })
                .detach();
            }
        }
    }

    fn apply_conflict_reload(
        &mut self,
        result: Result<ServiceFile, FsError>,
        remote: Option<RemoteFs>,
        path: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.editors.iter().position(|file| file.path == path) else {
            return;
        };
        match result {
            Ok(content) => {
                // A conflict reload replaces the buffer in place, so keep the
                // monotonic version the line-index cache keys on.
                let previous = self.editors[index].version;
                let mut reloaded = Self::reloaded_open_file(content, remote, None, false);
                reloaded.adopt_revision_of(previous);
                self.editors[index] = reloaded;
                self.refresh_diff_models(cx);
            }
            Err(error) => {
                self.editors[index].error = Some(error.to_string());
            }
        }
        cx.notify();
    }

    pub(super) fn close_editor_at(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.editors.len() {
            return;
        }
        if self.editors[index].dirty() && !self.save_file_at(index, false, cx) {
            // A remote write may still be in flight. Remember the request and
            // close from the completion callback: removing the tab now would
            // lose the buffer if that write fails.
            if self.editors[index].saving {
                self.editors[index].close_after_save = true;
            }
            self.active_editor = index;
            cx.notify();
            return;
        }
        if self.editors[index].preview {
            // Do not keep a parsed document alive for a closed tab.
            self.markdown_cache.clear();
        }
        if self.editors[index].diff.is_some() {
            // The cache holds the view alive, so drop it with the tab.
            *self.diff_rows_cache.borrow_mut() = None;
        }
        self.editors.remove(index);
        // Closing a tab before the active one shifts every later index down.
        // Clamping alone selected the wrong tab after that.
        self.active_editor = if self.active_editor > index {
            self.active_editor - 1
        } else {
            self.active_editor.min(self.editors.len().saturating_sub(1))
        };
        if self.editors.is_empty() {
            self.editor_fullscreen = false;
            self.reset_editor_drawer();
            // Closing the last file returns the keyboard to the terminal, the
            // way a normal IDE does, instead of leaving focus on a dead handle.
            self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        } else {
            self.focus_editor_pending = true;
        }
        cx.notify();
    }

    pub(super) fn unique_title(&self, base: &str) -> String {
        let exists = |title: &str| {
            self.panes.values().any(|pane| pane.title == title)
                || self.layout.tabs.iter().any(|tab| tab.title == title)
        };
        if !exists(base) {
            return base.to_string();
        }
        let mut index = 2;
        loop {
            let candidate = format!("{base} #{index}");
            if !exists(&candidate) {
                return candidate;
            }
            index += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::diff::{
        diff_hunk_flat_index, diff_list_rows, diff_selected_text, diff_side_copy_text,
        diff_working_line,
    };
    use super::*;

    /// Build an index for `text` as tab 1, revision 1. The tests below are
    /// about line splitting; cache identity has its own test.
    fn index_of(text: &str, max_lines: usize) -> EditorLineIndex {
        EditorLineIndex::new(text, 1, 1, max_lines)
    }

    #[test]
    fn editor_line_index_matches_split_semantics() {
        let text = "one\ntwo\n\nfour";
        let index = index_of(text, 100);
        let lines: Vec<&str> = index
            .ranges
            .iter()
            .map(|range| &text[range.clone()])
            .collect();
        assert_eq!(lines, vec!["one", "two", "", "four"]);
        assert_eq!(index.max_columns, 4);

        let trailing = "one\n";
        let index = index_of(trailing, 100);
        assert_eq!(index.len(), 2);
        assert_eq!(&trailing[index.ranges[1].clone()], "");

        let capped = "a\nb\nc\n";
        let index = index_of(capped, 2);
        assert_eq!(index.len(), 2);
        assert_eq!(&capped[index.ranges[1].clone()], "b");
    }

    #[test]
    fn diff_selection_copies_unicode_and_intervening_lines() {
        let lines = ["alpha", "中文", "", "tail"];
        let selection = DiffTextSelection::new(
            DiffSide::Old,
            DiffTextPosition::new(1, 1),
            DiffTextPosition::new(3, 2),
        );
        assert_eq!(
            diff_selected_text(selection, lines.iter().copied()).as_deref(),
            Some("文\n\nta")
        );

        let reversed = DiffTextSelection::new(DiffSide::Old, selection.focus, selection.anchor);
        assert_eq!(
            diff_selected_text(reversed, lines.iter().copied()),
            diff_selected_text(selection, lines.iter().copied())
        );
    }

    #[test]
    fn diff_selection_includes_the_trailing_newline_between_lines() {
        let lines = ["alpha", "beta"];
        let selection = DiffTextSelection::new(
            DiffSide::Old,
            DiffTextPosition::new(0, 0),
            DiffTextPosition::new(1, 0),
        );
        assert_eq!(
            diff_selected_text(selection, lines.iter().copied()).as_deref(),
            Some("alpha\n")
        );
    }

    #[test]
    fn a_generated_new_side_copies_a_selection_or_its_line() {
        // A staged/comparison diff has no working buffer, so Copy must read the
        // view's own New-side lines instead of the empty `OpenFile::text`.
        let lines: Vec<String> = ["alpha", "beta", "gamma"]
            .iter()
            .map(|line| (*line).to_string())
            .collect();
        let selection = DiffTextSelection::new(
            DiffSide::New,
            DiffTextPosition::new(0, 2),
            DiffTextPosition::new(1, 2),
        );
        assert_eq!(
            diff_side_copy_text(Some(selection), DiffSide::New, &lines).as_deref(),
            Some("pha\nbe")
        );
        // An empty selection copies the focused line with its newline.
        let caret = DiffTextSelection::new(
            DiffSide::New,
            DiffTextPosition::new(1, 0),
            DiffTextPosition::new(1, 0),
        );
        assert_eq!(
            diff_side_copy_text(Some(caret), DiffSide::New, &lines).as_deref(),
            Some("beta\n")
        );
        // The last line has no trailing newline to copy.
        let tail = DiffTextSelection::new(
            DiffSide::New,
            DiffTextPosition::new(2, 0),
            DiffTextPosition::new(2, 0),
        );
        assert_eq!(
            diff_side_copy_text(Some(tail), DiffSide::New, &lines).as_deref(),
            Some("gamma")
        );
        assert_eq!(diff_side_copy_text(None, DiffSide::New, &lines), None);
        assert_eq!(diff_side_copy_text(None, DiffSide::Old, &[]), None);
    }

    #[test]
    fn the_diff_right_column_matches_a_plain_split() {
        // The diff's working-tree column used to split the whole file per
        // painted slice. It now slices a cached index, which must address the
        // same lines `str::split` produced: one trailing newline is not a line.
        for text in ["", "a", "a\n", "a\nb", "a\nb\n", "a\n\n", "\n", "a\nb\nc\n"] {
            let index = index_of(text, 100);
            let expected: Vec<&str> = if text.is_empty() {
                Vec::new()
            } else {
                text.strip_suffix('\n')
                    .unwrap_or(text)
                    .split('\n')
                    .collect()
            };
            let actual: Vec<&str> = (1..=index.len() + 1)
                .filter_map(|line| diff_working_line(text, &index, line))
                .collect();
            assert_eq!(actual, expected, "text={text:?}");
        }
    }

    #[test]
    fn editor_close_scopes_list_the_remaining_tabs() {
        let clean = |_: usize| false;
        assert_eq!(
            editor_close_targets(4, 1, EditorCloseScope::This, clean),
            vec![1]
        );
        assert_eq!(
            editor_close_targets(4, 1, EditorCloseScope::Others, clean),
            vec![0, 2, 3]
        );
        assert_eq!(
            editor_close_targets(4, 1, EditorCloseScope::Right, clean),
            vec![2, 3]
        );
        assert_eq!(
            editor_close_targets(4, 1, EditorCloseScope::Left, clean),
            vec![0]
        );
        assert!(editor_close_targets(4, 4, EditorCloseScope::Right, clean).is_empty());
        assert!(editor_close_targets(4, 0, EditorCloseScope::Left, clean).is_empty());
        assert_eq!(
            editor_close_targets(4, 1, EditorCloseScope::All, clean),
            vec![0, 1, 2, 3]
        );
    }

    #[test]
    fn closing_saved_tabs_leaves_dirty_buffers_open() {
        // Tabs 0 and 3 are clean; 1 and 2 hold unsaved edits.
        let dirty = |index: usize| index == 1 || index == 2;
        assert_eq!(
            editor_close_targets(4, 1, EditorCloseScope::Saved, dirty),
            vec![0, 3]
        );
        // With nothing dirty the whole bar closes; with everything dirty it
        // closes nothing, and `target` never matters for this scope.
        assert_eq!(
            editor_close_targets(4, 1, EditorCloseScope::Saved, |_| false),
            vec![0, 1, 2, 3]
        );
        assert!(editor_close_targets(4, 1, EditorCloseScope::Saved, |_| true).is_empty());
    }

    /// The key vocabulary of the text area, driven without a window. ED-5 was
    /// an IME composition mark left behind by a cancelled composition that
    /// gated every key at the top of `editor_key`; these tests pin the editing
    /// keys to the buffer alone, which is what the handler now does.
    #[test]
    fn editing_keys_never_depend_on_an_ime_mark() {
        let mut file = open_file("abc");
        file.cursor = file.text.len();
        // A composition in progress: the preedit lives in the buffer and its
        // range is the marked one. Windows does not report the end of the
        // composition to the app, so the mark outlives it.
        let caret = file.cursor;
        let marked = replace_editor_text(&mut file, caret..caret, "zhong", true);
        // Escape cancels: the preedit is removed without touching history.
        replace_editor_text(&mut file, marked, "", false);
        assert_eq!(file.text, "abc");

        assert!(apply_editor_text_key(&mut file, "backspace", false));
        assert_eq!(file.text, "ab", "Backspace must delete after a cancel");

        assert!(apply_editor_text_key(&mut file, "left", false));
        assert!(apply_editor_text_key(&mut file, "delete", false));
        assert_eq!(file.text, "a", "Delete must delete after a cancel");

        assert!(apply_editor_text_key(&mut file, "enter", false));
        assert_eq!(file.text, "a\n", "Enter must insert after a cancel");
        assert!(apply_editor_text_key(&mut file, "right", false));

        // Printable keys stay with WM_CHAR, so they are not consumed here.
        assert!(!apply_editor_text_key(&mut file, "z", false));
        assert_eq!(file.text, "a\n");
    }

    #[test]
    fn a_reloaded_buffer_that_changed_size_is_refused() {
        // Replace All can rewrite an open file while its cached index still
        // describes the previous text; the last cached range must not be
        // trusted once the buffer grows (it used to panic while slicing).
        let text = "# Smoke\n\noriginal\nchanged line\n";
        let index = index_of(text, 100);
        assert!(index.fits(1, 1, text));
        assert!(!index.fits(1, 1, &format!("{text}{}", "x".repeat(10))));
        assert!(!index.fits(1, 1, "# Smoke\n\noriginal\n"));
    }

    fn open_file(text: &str) -> OpenFile {
        OpenFile::from_content(FileContent {
            path: "a.txt".to_string(),
            abs_path: PathBuf::from("a.txt"),
            root: None,
            text: text.to_string(),
            etag: String::new(),
            mtime: 0,
            size: text.len() as u64,
            language: "text".to_string(),
            binary: false,
            image: false,
            truncated: false,
            line_count: text.lines().count(),
            encoding: TextEncoding::Utf8,
            eol: LineEnding::Lf,
        })
    }

    #[test]
    fn a_dirty_tab_survives_a_reload_of_the_same_path() {
        let mut existing = open_file("saved");
        existing.text.push_str("\nedited");
        existing.touch();
        assert!(existing.dirty());
        assert!(
            !may_replace_editor(&existing, &open_file("saved")),
            "a reload must not discard unsaved edits"
        );
        // Identical text means there is nothing to lose.
        assert!(may_replace_editor(&existing, &open_file("saved\nedited")));
        let clean = open_file("saved");
        assert!(may_replace_editor(&clean, &open_file("changed")));
    }

    #[test]
    fn the_line_index_only_fits_the_buffer_it_was_built_for() {
        // "α\nb" is 4 bytes with a line ending at byte 2; "aé\n" is also 4
        // bytes but byte 2 falls inside 'é'. The index must refuse the second
        // buffer instead of slicing at a non-boundary and panicking.
        let index = EditorLineIndex::new("α\nb", 7, 3, 100);
        assert!(index.fits(7, 3, "α\nb"));
        // Reopening the same path builds a new tab (a new id) at version 0, so
        // the tab id alone refuses the previous buffer.
        assert!(!index.fits(8, 3, "aé\n"));
        // A same-length edit that bumped the revision is refused without
        // looking at the text.
        assert!(!index.fits(7, 4, "aé\n"));
        // A resize is refused even when the revision did not move: a mutation
        // path that forgot `touch` still cannot slice out of bounds.
        assert!(!index.fits(7, 3, "α\nbb"));
    }

    /// Every way the buffer changes must leave the two things the caches and
    /// the close guards rely on in agreement: `version` moved, and `dirty`
    /// equals `text != original`. `dirty()` itself cross-checks the flag in
    /// tests, so a missed `touch` fails here.
    #[test]
    fn every_buffer_mutation_entry_point_keeps_dirty_and_version_in_sync() {
        let mut file = open_file("one\ntwo\n");
        file.cursor = 0;
        let version = file.version;
        replace_editor_text(&mut file, 0..0, "x", true);
        assert_eq!(file.text, "xone\ntwo\n");
        assert!(file.version > version);
        assert!(file.dirty());

        // Undo lands back on the saved text: the tab is clean again, but the
        // buffer did change, so the revision has to move too.
        let version = file.version;
        undo_edit(&mut file);
        assert_eq!(file.text, "one\ntwo\n");
        assert!(file.version > version);
        assert!(!file.dirty(), "undone back to the saved text is clean");

        let version = file.version;
        redo_edit(&mut file);
        assert!(file.version > version);
        assert!(file.dirty());

        // The three caret edits.
        let mut file = open_file("one\ntwo\n");
        file.cursor = 3;
        insert_at_caret(&mut file, "  ");
        assert_eq!(file.text, "one  \ntwo\n");
        assert!(file.dirty());

        let mut file = open_file("one\ntwo\n");
        file.cursor = 3;
        remove_before_caret(&mut file);
        assert_eq!(file.text, "on\ntwo\n");
        assert!(file.dirty());

        let mut file = open_file("one\ntwo\n");
        file.cursor = 0;
        remove_after_caret(&mut file);
        assert_eq!(file.text, "ne\ntwo\n");
        assert!(file.dirty());

        // A no-op edit must not dirty a clean tab or move its revision: the
        // caret is at the start for one and at the end for the other.
        let mut file = open_file("one\n");
        file.cursor = 0;
        let version = file.version;
        remove_before_caret(&mut file);
        file.cursor = file.text.len();
        remove_after_caret(&mut file);
        assert_eq!(file.version, version);
        assert!(!file.dirty());

        // Saving: `original` moves, the buffer does not, so the revision stays
        // and the tab becomes clean.
        let mut file = open_file("one\n");
        replace_editor_text(&mut file, 0..1, "O", true);
        let version = file.version;
        file.set_original(file.text.clone());
        assert_eq!(file.version, version);
        assert!(!file.dirty());

        // A save that raced with typing: the buffer moved on, so it is dirty.
        file.text.push_str("two\n");
        file.touch();
        file.set_original("O\n".to_string());
        assert!(file.dirty());

        // A reload of the same path is clean but must advance the revision, or
        // an index built for the old buffer could be reused.
        let mut file = open_file("one\n");
        let version = file.version;
        file.reload_text("two\n".to_string());
        assert!(file.version > version);
        assert!(!file.dirty());
        assert_eq!(file.text, "two\n");

        // A hot-exit restore comes back with the edited text and the on-disk
        // text, and must be dirty.
        let mut file = open_file("one\n");
        let version = file.version;
        file.restore_buffer("edited\n".to_string(), "one\n".to_string());
        assert!(file.version > version);
        assert!(file.dirty());

        // Replacing the whole tab keeps its revision monotonic.
        let file = open_file("one\n");
        let previous = file.version;
        let mut replacement = open_file("two\n");
        replacement.adopt_revision_of(previous);
        assert_eq!(replacement.version, previous.wrapping_add(1));
        assert!(!replacement.dirty());
    }

    #[test]
    fn editor_line_index_reports_lines_hidden_by_the_cap() {
        let text = "a\nb\nc\nd\n";
        let index = index_of(text, 3);
        assert_eq!(index.len(), 3);
        assert_eq!(index.hidden_lines, 2);
        let full = index_of(text, 100);
        assert_eq!(full.hidden_lines, 0);
        assert_eq!(full.len(), 5);
        // The scroll extent never follows a pathological line past the cut.
        let long = format!("{}\n", "x".repeat(EDITOR_MAX_LINE_COLUMNS + 10));
        let index = index_of(&long, 10);
        assert_eq!(index.max_columns, EDITOR_MAX_LINE_COLUMNS);
    }

    #[test]
    fn a_pathological_line_is_clamped_to_the_column_budget() {
        let long = "x".repeat(EDITOR_MAX_LINE_COLUMNS + 10);
        let (line, clipped) = clamp_editor_line(&long);
        assert!(clipped);
        assert_eq!(line.chars().count(), EDITOR_MAX_LINE_COLUMNS);

        let (line, clipped) = clamp_editor_line("short");
        assert!(!clipped);
        assert_eq!(line, "short");
    }

    #[test]
    fn diff_flat_rows_show_the_whole_file_and_track_hunk_changes() {
        let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let new = old
            .replace("line 2\n", "line two\n")
            .replace("line 18\n", "line eighteen\n");
        let diff = FileDiff::build(
            "x",
            "x",
            false,
            Some(old.as_bytes()),
            Some(new.as_bytes()),
            false,
        );
        assert_eq!(diff.hunks.len(), 2, "the fixture needs two separate hunks");

        let full = diff_list_rows(&diff, &HashSet::new());
        let first_gap_collapsed = diff_list_rows(&diff, &HashSet::from([0]));
        let gap_count = full
            .iter()
            .find_map(|row| match row {
                DiffListRow::GapToggle { count, .. } => Some(*count),
                _ => None,
            })
            .expect("the file starts with an unchanged region");
        assert!(gap_count > 0);
        assert_eq!(full.len() - first_gap_collapsed.len(), gap_count);
        assert_eq!(
            full.iter()
                .filter(|row| matches!(row, DiffListRow::Context { .. } | DiffListRow::Line { .. }))
                .count(),
            diff.rows.len(),
            "the expanded list must contain every line in the file"
        );
        assert!(
            full.iter()
                .any(|row| matches!(row, DiffListRow::GapToggle { .. }))
        );

        for (hunk, entry) in diff.hunks.iter().enumerate() {
            let index = diff_hunk_flat_index(&diff, &HashSet::new(), hunk);
            match full[index] {
                DiffListRow::Line { row_index, .. } => {
                    assert_eq!(row_index, entry.first_change_row())
                }
                _ => panic!("hunk {hunk} should start on its first changed line"),
            }
        }
    }

    #[test]
    fn one_hunk_still_shows_the_unchanged_start_and_end_of_the_file() {
        let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let new = old.replace("line 10\n", "line ten\n");
        let diff = FileDiff::build(
            "x",
            "x",
            false,
            Some(old.as_bytes()),
            Some(new.as_bytes()),
            false,
        );
        assert_eq!(diff.hunks.len(), 1);

        let full = diff_list_rows(&diff, &HashSet::new());
        let visible_lines: Vec<_> = full
            .iter()
            .filter_map(|row| match row {
                DiffListRow::Context { old_line, new_line } => Some((*old_line, *new_line)),
                DiffListRow::Line { row_index, .. } => {
                    let row = &diff.rows[*row_index];
                    Some((row.old_line? - 1, row.new_line? - 1))
                }
                DiffListRow::GapToggle { .. } => None,
            })
            .collect();
        assert_eq!(visible_lines.len(), 20);
        assert_eq!(visible_lines.first(), Some(&(0, 0)));
        assert_eq!(visible_lines.last(), Some(&(19, 19)));
    }

    #[test]
    fn word_range_selects_the_identifier_under_the_cursor() {
        let text = "let value_1 = other;";
        assert_eq!(word_range(text, 6), (4, 11));
        assert_eq!(word_range(text, 0), (0, 3));
        // Punctuation selects an empty range.
        assert_eq!(word_range(text, 12), (12, 12));
    }

    #[test]
    fn line_range_includes_the_trailing_newline() {
        let text = "one\ntwo\nthree";
        assert_eq!(line_range(text, 0), (0, 4));
        assert_eq!(line_range(text, 5), (4, 8));
        assert_eq!(line_range(text, 10), (8, 13));
    }

    #[test]
    fn line_selection_is_lazy_about_lines_outside_the_selection() {
        // A selection before the line must not subtract line.start.
        assert_eq!(line_selection(&(300..320), &(100..200)), None);
        // A selection after the line.
        assert_eq!(line_selection(&(0..20), &(40..60)), None);
        // Partial overlap on both sides.
        assert_eq!(line_selection(&(100..400), &(300..450)), Some(200..300));
        // Entirely inside the line.
        assert_eq!(line_selection(&(0..20), &(5..10)), Some(5..10));
    }

    #[test]
    fn indent_guides_follow_each_two_space_level() {
        assert_eq!(indent_guide_levels(""), 0);
        assert_eq!(indent_guide_levels("code"), 0);
        assert_eq!(indent_guide_levels(" one"), 0);
        assert_eq!(indent_guide_levels("  one"), 1);
        assert_eq!(indent_guide_levels("    one"), 2);
        // A half level paints the finished levels only, and tabs do not count
        // because the editor renders each as a single glyph.
        assert_eq!(indent_guide_levels("     one"), 2);
        assert_eq!(indent_guide_levels("\t\tone"), 0);
        assert_eq!(indent_guide_levels(&" ".repeat(1000)), 30);
    }

    #[test]
    fn syntax_colours_are_split_around_background_runs() {
        let colour = gpui::hsla(0.6, 0.8, 0.5, 1.0);
        let token = |start: usize, end: usize| {
            (
                start..end,
                HighlightStyle {
                    color: Some(colour),
                    ..Default::default()
                },
            )
        };
        let background = |start: usize, end: usize| {
            (
                start..end,
                HighlightStyle {
                    background_color: Some(gpui::hsla(0.0, 0.0, 0.0, 1.0)),
                    ..Default::default()
                },
            )
        };

        // A background run inside a token splits it, keeping the colour on
        // every piece; `StyledText` requires disjoint, sorted ranges.
        let merged = merge_editor_highlights(vec![token(0, 10)], vec![background(3, 6)]);
        assert_eq!(
            merged
                .iter()
                .map(|(range, _)| range.clone())
                .collect::<Vec<_>>(),
            vec![0..3, 3..6, 6..10]
        );
        assert_eq!(merged[0].1.color, Some(colour));
        assert!(merged[0].1.background_color.is_none());
        assert_eq!(merged[1].1.color, Some(colour));
        assert!(merged[1].1.background_color.is_some());
        assert_eq!(merged[2].1.color, Some(colour));
        assert!(merged[2].1.background_color.is_none());

        // Tokens alone, or overlays alone, pass through.
        let only_tokens = merge_editor_highlights(vec![token(0, 4)], Vec::new());
        assert_eq!(only_tokens.len(), 1);
        assert_eq!(only_tokens[0].0, 0..4);
        let only_background = merge_editor_highlights(Vec::new(), vec![background(2, 5)]);
        assert_eq!(only_background.len(), 1);
        assert_eq!(only_background[0].0, 2..5);

        // Adjacent pieces of the same style are joined back into one run.
        let joined =
            merge_editor_highlights(vec![token(0, 4), token(4, 8)], vec![background(0, 8)]);
        assert_eq!(joined.len(), 1);
        assert_eq!(joined[0].0, 0..8);
        assert!(joined[0].1.background_color.is_some());
    }
}
