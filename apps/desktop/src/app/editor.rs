//! Editor: open files, save/autosave, find/replace, diff, navigation and rendering.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::image_info::ImageLimit;
use super::*;

use cob_gitcmd::PathPlatform;

use crate::fs_service::{FilesService, FsReply, ServiceFile};

/// Render a line split around its changed span, with the real characters
/// intact. A whitespace-only span gets a minimum width so an added or removed
/// space is still a visible block of stronger colour.
fn diff_span_text(
    text: &str,
    highlight: Option<(Range<usize>, u32)>,
    text_color: u32,
) -> AnyElement {
    let Some((range, color)) = highlight else {
        return text.to_string().into_any_element();
    };
    let start = range.start.min(text.len());
    let end = range.end.min(text.len()).max(start);
    if start >= end {
        return text.to_string().into_any_element();
    }
    let before = &text[..start];
    let changed = &text[start..end];
    let after = &text[end..];
    let whitespace = changed.chars().all(char::is_whitespace);
    div()
        .flex()
        .items_center()
        .whitespace_nowrap()
        .text_color(rgba(text_color))
        .when(!before.is_empty(), |this| this.child(before.to_string()))
        .child(
            div()
                .flex_shrink_0()
                .h(px(16.0))
                .flex()
                .items_center()
                .bg(rgba(color))
                .when(whitespace, |this| this.min_w(px(8.0)))
                .child(changed.to_string()),
        )
        .when(!after.is_empty(), |this| this.child(after.to_string()))
        .into_any_element()
}

fn diff_cursor_text(text: &str, column: usize, color: u32) -> AnyElement {
    let caret = text
        .char_indices()
        .nth(column)
        .map(|(offset, _)| offset)
        .unwrap_or(text.len());
    div()
        .flex()
        .items_center()
        .whitespace_nowrap()
        .text_color(rgba(color))
        .child(text[..caret].to_string())
        .child(
            div()
                .w(px(2.0))
                .h(px(15.0))
                .flex_shrink_0()
                .bg(rgba(theme::accent())),
        )
        .child(text[caret..].to_string())
        .into_any_element()
}

fn diff_gutter(line: Option<usize>, changed: bool) -> AnyElement {
    div()
        .w(px(38.0))
        .flex_shrink_0()
        .pr_1()
        .text_right()
        .text_xs()
        .text_color(rgba(if changed {
            theme::text_secondary()
        } else {
            theme::dim()
        }))
        .child(line.map(|line| line.to_string()).unwrap_or_default())
        .into_any_element()
}

fn diff_cell_text(text: Option<&String>, color: u32) -> AnyElement {
    div()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_xs()
        .text_color(rgba(color))
        .child(text.cloned().unwrap_or_default())
        .into_any_element()
}

fn diff_context_row(
    old_line: usize,
    new_line: usize,
    old_text: Option<&String>,
    new_text: Option<&String>,
) -> AnyElement {
    div()
        .flex()
        .h(px(18.0))
        .flex_shrink_0()
        .w_full()
        .child(
            div()
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .overflow_hidden()
                .child(diff_gutter(Some(old_line), false))
                .child(diff_cell_text(old_text, theme::text_secondary())),
        )
        .child(
            div()
                .w(px(24.0))
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(px(1.0)).h_full().bg(rgba(theme::border_soft()))),
        )
        .child(
            div()
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .overflow_hidden()
                .child(diff_gutter(Some(new_line), false))
                .child(diff_cell_text(new_text, theme::text_secondary())),
        )
        .into_any_element()
}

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
}

impl EditorLineIndex {
    fn new(text: &str, max_lines: usize) -> Self {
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
        }
    }

    fn len(&self) -> usize {
        self.ranges.len()
    }

    /// Ranges stay valid only for the text they were built from. Edits bump
    /// `OpenFile::version`, but a reload replaces the whole file and resets the
    /// version to 0, so a cached index can outlive its buffer. Requiring the
    /// original byte length keeps slicing in bounds and refuses a shrunk or
    /// grown buffer.
    ///
    /// A same-length reload is still a different buffer: a byte offset that
    /// fell before a multi-byte character can now point into the middle of one,
    /// and `&text[range]` panics. Every boundary is therefore checked against
    /// the candidate text, and each line must still end at `\n` (or the end of
    /// the buffer), which is the invariant `new` establishes.
    fn fits(&self, text: &str) -> bool {
        self.text_len == text.len()
            && self.ranges.iter().all(|range| {
                range.start <= range.end
                    && text.is_char_boundary(range.start)
                    && text.is_char_boundary(range.end)
                    && (range.end == text.len() || text.as_bytes()[range.end] == b'\n')
            })
    }

    /// Byte range of line `index`, past the end when the buffer is shorter.
    fn range(&self, index: usize) -> Option<Range<usize>> {
        self.ranges.get(index).cloned()
    }
}

/// One line of the working-tree text, as `working_lines` would have split it.
///
/// `working_lines` strips one trailing newline, so the empty range an index
/// reports after the final `\n` is not a line of the file.
fn diff_working_line<'a>(text: &'a str, lines: &EditorLineIndex, line: usize) -> Option<&'a str> {
    let index = line.checked_sub(1)?;
    let range = lines.range(index)?;
    if range.is_empty() && range.start == text.len() {
        return None;
    }
    text.get(range)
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

fn selection_highlight() -> HighlightStyle {
    HighlightStyle {
        background_color: Some(Hsla::from(rgb(theme::selection_bg()))),
        ..Default::default()
    }
}

/// One row of the flattened diff list. Gaps become a toggle row plus one row
/// per expanded context line, so every entry is the same height and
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

fn diff_list_rows(diff: &FileDiff, expanded: &HashSet<usize>) -> Vec<DiffListRow> {
    let mut rows = Vec::new();
    for (hunk_index, hunk) in diff.hunks.iter().enumerate() {
        if hunk_index > 0 {
            let previous = &diff.hunks[hunk_index - 1];
            let gap_index = hunk_index - 1;
            let old_start = previous.old_start() + previous.old_len();
            let new_start = previous.new_start() + previous.new_len();
            let count = hunk.old_start().saturating_sub(old_start);
            if count > 0 {
                rows.push(DiffListRow::GapToggle { gap_index, count });
                if expanded.contains(&gap_index) {
                    for offset in 0..count {
                        rows.push(DiffListRow::Context {
                            old_line: old_start + offset,
                            new_line: new_start + offset,
                        });
                    }
                }
            }
        }
        for row_index in hunk.first_row()..hunk.last_row() {
            rows.push(DiffListRow::Line {
                row_index,
                revert_hunk: (row_index == hunk.first_change_row()).then_some(hunk_index),
            });
        }
    }
    rows
}

/// Flat index of the first line of `hunk_index`, mirroring [`diff_list_rows`].
fn diff_hunk_flat_index(diff: &FileDiff, expanded: &HashSet<usize>, hunk_index: usize) -> usize {
    let mut index = 0;
    for (position, hunk) in diff.hunks.iter().enumerate() {
        if position > 0 {
            let previous = &diff.hunks[position - 1];
            let gap_index = position - 1;
            let count = hunk
                .old_start()
                .saturating_sub(previous.old_start() + previous.old_len());
            if count > 0 {
                index += 1;
                if expanded.contains(&gap_index) {
                    index += count;
                }
            }
        }
        if position == hunk_index {
            return index;
        }
        index += hunk.last_row() - hunk.first_row();
    }
    index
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

    pub(super) fn open_diff(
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
                borrowed.diff.path == path && borrowed.diff.staged == staged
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
    pub(super) fn load_diff(
        &mut self,
        path: &str,
        orig_path: Option<&str>,
        staged: bool,
        focus_hunk: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let ticket = focus_hunk.is_none().then(|| self.begin_editor_open());
        self.load_diff_inner(path, orig_path, staged, focus_hunk, ticket, cx);
    }

    /// Refresh a diff tab that is already on screen after a Git action. A
    /// background refresh never activates a tab or recreates one the user
    /// closed while the request was in flight.
    pub(super) fn load_diff_inner(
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
            self.git_error = Some(self.tr("not a git repository", "不是 Git 仓库"));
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

    pub(super) fn diff_focus_hunk(&mut self, index: usize, cx: &mut Context<Self>) {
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
        let flat = diff_hunk_flat_index(&borrowed.diff, &borrowed.expanded_gaps, index);
        drop(borrowed);
        self.diff_scroll.scroll_to_item(flat, ScrollStrategy::Top);
        cx.notify();
    }

    /// Move to the next/previous changed block in the active side-by-side
    /// diff, wrapping at the ends the way VS Code's diff review does.
    pub(super) fn diff_nav(&mut self, delta: isize, cx: &mut Context<Self>) {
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
    pub(super) fn diff_undo_revert(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            return;
        };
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
            let result = match GitRepo::new(&repo_root) {
                Ok(repo) => if staged {
                    repo.apply_index_patch(&patch)
                } else {
                    repo.apply_worktree_patch(&patch)
                }
                .map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            match result {
                Ok(()) => {
                    self.refresh_git(cx);
                    self.load_diff(&path, orig_path.as_deref(), staged, None, cx);
                }
                Err(error) => {
                    let message = self.diff_revert_error(&error);
                    let mut borrowed = view.borrow_mut();
                    borrowed.busy = false;
                    borrowed.error = Some(message);
                    cx.notify();
                }
            }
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
    pub(super) fn diff_reload_active(&mut self, cx: &mut Context<Self>) {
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
    pub(super) fn diff_revert_hunk(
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
        let (path, orig_path, staged, remote, repo_root) = {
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
            let result = {
                let borrowed = view.borrow();
                // Use the repository this tab was opened from. `self.git`
                // follows the active workspace and may point at another repo
                // after a workspace switch; applying the hunk there would
                // modify the wrong file.
                match GitRepo::new(&repo_root) {
                    Ok(repo) => if staged {
                        repo.revert_index_hunk(&borrowed.diff, hunk_index)
                    } else {
                        repo.revert_worktree_hunk(&borrowed.diff, hunk_index)
                    }
                    .map_err(|error| error.to_string()),
                    Err(error) => Err(error.to_string()),
                }
            };
            match result {
                Ok(()) => {
                    self.remember_diff_revert(&path, staged, undo_patch, None);
                    self.refresh_git(cx);
                    self.load_diff(&path, orig_path.as_deref(), staged, Some(hunk_index), cx);
                }
                Err(error) => {
                    let message = self.diff_revert_error(&error);
                    let mut borrowed = view.borrow_mut();
                    borrowed.busy = false;
                    borrowed.error = Some(message);
                    cx.notify();
                }
            }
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
        let Some(fs) = self.active_remote() else {
            let mut borrowed = view.borrow_mut();
            borrowed.busy = false;
            borrowed.error = Some(self.tr(
                "remote workspace is no longer connected",
                "远程工作区已断开连接",
            ));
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

    pub(super) fn open_commit(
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
            self.git_error = Some(self.tr("invalid commit id", "无效的提交 ID"));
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
    pub(super) fn open_stash(&mut self, commit: String, cx: &mut Context<Self>) {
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
            self.git_error = Some(self.tr("not a git repository", "不是 Git 仓库"));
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
        let remote = self.active_remote().is_some();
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
            if let Some(line) = line
                && let Some(file) = self.active_file_mut()
            {
                file.cursor = line_column_offset(&file.text, line.saturating_sub(1), column);
                self.reveal_editor_cursor();
            }
            if self.settings.explorer.auto_reveal {
                self.reveal_open_path(path, remote, cx);
            }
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
                let preview = self.settings.editor.preview_tabs;
                if remember {
                    self.remember_position(&target);
                }
                self.set_active_file(file, preview, cx);
                if self.settings.explorer.auto_reveal {
                    self.reveal_open_path(path, remote, cx);
                }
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

    /// Where the caret is right now, if Alt+Left could come back to it. Diff
    /// and commit views are rendered on demand, so they are not positions the
    /// history can restore.
    pub(super) fn nav_position(&self) -> Option<NavPosition> {
        self.position_of(self.active_editor)
    }

    pub(super) fn position_of(&self, index: usize) -> Option<NavPosition> {
        let file = self.editors.get(index)?;
        if file.read_only {
            return None;
        }
        let (line, column) = file.cursor_line_column();
        Some(NavPosition {
            path: file.path.clone(),
            line,
            column,
        })
    }

    /// Remember the caret before a deliberate jump (opening a file, a click,
    /// a palette result) so Alt+Left can retrace it.
    pub(super) fn remember_position(&mut self, target: &NavPosition) {
        let current = self.nav_position();
        self.nav.note(current, target);
    }

    pub(super) fn navigate_back(&mut self, cx: &mut Context<Self>) {
        let current = self.nav_position();
        if let Some(target) = self.nav.go_back(current) {
            self.navigate_to(&target, cx);
        }
    }

    pub(super) fn navigate_forward(&mut self, cx: &mut Context<Self>) {
        let current = self.nav_position();
        if let Some(target) = self.nav.go_forward(current) {
            self.navigate_to(&target, cx);
        }
    }

    pub(super) fn navigate_to(&mut self, target: &NavPosition, cx: &mut Context<Self>) {
        if let Some(index) = self
            .editors
            .iter()
            .position(|file| file.path == target.path)
        {
            self.active_editor = index;
            if let Some(file) = self.active_file_mut() {
                file.cursor = line_column_offset(&file.text, target.line, target.column);
            }
            self.focus_editor_pending = true;
            self.reveal_editor_cursor();
            cx.notify();
            return;
        }
        self.open_service_path(
            &target.path,
            Some(target.line + 1),
            target.column,
            false,
            cx,
        );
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
        match service.write_file_encoded(&path, &text, encoding, eol, expected, force) {
            FsReply::Ready(result) => self.finish_save(id, result, &text, remote.is_some(), cx),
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
                        this.finish_save(id, result, &saved_text, true, cx);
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
                file.original = saved_text.to_string();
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
            if !remote {
                self.refresh_quick_diff();
            }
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

    /// Recompute side-by-side rows after the editable right side changed. The
    /// text is already visible; this only updates hunk alignment and colours.
    pub(super) fn refresh_diff_models(&mut self, cx: &mut Context<Self>) {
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
            borrowed.expanded_gaps.clear();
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

    pub(super) fn schedule_autosave(&mut self, cx: &mut Context<Self>) {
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
                let mut file = OpenFile::from_service(content, remote);
                file.cursor = editor_floor_char_boundary(&file.text, cursor);
                file.tab_preview = preview;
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
        let previewing = file.preview;
        if previewing {
            self.preview_scroll.scroll_to_item(0);
        } else {
            self.markdown_cache.clear();
            self.focus_editor_pending = true;
        }
        cx.notify();
    }

    /// Line ranges for `file`, rebuilt only when the buffer changes.
    ///
    /// The editor and the diff's working-tree column both address lines by
    /// index, so they share one index per (path, version).
    fn editor_line_index(&self, file: &OpenFile) -> Rc<EditorLineIndex> {
        let cached = {
            let cache = self.editor_lines_cache.borrow();
            cache.as_ref().and_then(|(path, version, lines)| {
                (path == &file.path && *version == file.version && lines.fits(&file.text))
                    .then(|| lines.clone())
            })
        };
        match cached {
            Some(lines) => lines,
            None => {
                let lines = Rc::new(EditorLineIndex::new(&file.text, EDITOR_MAX_LINES));
                *self.editor_lines_cache.borrow_mut() =
                    Some((file.path.clone(), file.version, lines.clone()));
                lines
            }
        }
    }

    pub(super) fn render_markdown_preview(&self, file: &OpenFile, width: f32) -> AnyElement {
        // The parse is cached per (tab, version, length); the element tree is
        // still rebuilt because every frame paints a fresh tree.
        let body = match self
            .markdown_cache
            .blocks(file.id, file.version, &file.text)
        {
            Some(blocks) => markdown::render_blocks(&blocks, width),
            None => markdown::render_too_large(),
        };
        div()
            .id("markdown-preview")
            .flex_1()
            .min_h(px(0.0))
            .overflow_scroll()
            .track_scroll(&self.preview_scroll)
            .child(body)
            .into_any_element()
    }

    /// Open the find bar (and optionally its replace row) and focus the query.
    pub(super) fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        if replace {
            self.find.replace_open = true;
        }
        if !self.find.open {
            self.find.open = true;
            self.find.signature = None;
        }
        // The editor's focus is restored from a pending flag on the next frame;
        // without clearing it the query input would lose focus immediately.
        self.focus_editor_pending = false;
        self.sync_find(cx);
        let input = self.find.query.clone();
        input.read(cx).focus(window);
        cx.notify();
    }

    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find.open = false;
        self.find.matches.clear();
        self.find.error = None;
        self.find.index = None;
        self.find.signature = None;
        window.focus(&self.editor_focus);
        self.focus_editor_pending = false;
        cx.notify();
    }

    /// Rescan the buffer when the query, the options or the text changed.
    /// Called from `render`, so it must stay cheap when nothing changed.
    pub(super) fn sync_find(&mut self, cx: &mut Context<Self>) {
        if !self.find.open {
            return;
        }
        let query = self.find.query.read(cx).value().to_string();
        let case_sensitive = self.find.case_sensitive;
        let whole_word = self.find.whole_word;
        let regex = self.find.regex;
        let preserve_case = self.find.preserve_case;
        let Some(file) = self.active_file() else {
            self.find.matches.clear();
            self.find.error = None;
            self.find.index = None;
            self.find.signature = None;
            return;
        };
        let signature = FindSignature {
            path: file.path.clone(),
            version: file.version,
            len: file.text.len(),
            query: query.clone(),
            case_sensitive,
            whole_word,
            regex,
            preserve_case,
        };
        if self.find.signature.as_ref() == Some(&signature) {
            return;
        }
        let options_changed = self.find.signature.as_ref().map_or(true, |previous| {
            previous.query != signature.query
                || previous.case_sensitive != case_sensitive
                || previous.whole_word != whole_word
                || previous.regex != regex
                || previous.preserve_case != preserve_case
                || previous.path != signature.path
        });
        let text = file.text.clone();
        let cursor = file.cursor;
        // An invalid pattern produces no matches; the bar must say so instead
        // of reporting "no results".
        self.find.error = find::query_error(&query, regex, whole_word);
        let matches = find::find_matches(&text, &query, case_sensitive, whole_word, regex);
        self.find.index = if matches.is_empty() {
            None
        } else if options_changed {
            // Start from the caret the way other editors do: the first match at
            // or after it, wrapping to the last one before it.
            matches
                .iter()
                .position(|range| range.start >= cursor)
                .or(Some(matches.len() - 1))
        } else {
            self.find
                .index
                .filter(|index| *index < matches.len())
                .or(Some(0))
        };
        self.find.matches = matches;
        self.find.signature = Some(signature);
        if options_changed {
            self.reveal_find_match();
        }
        cx.notify();
    }

    /// Drop the cached matches and rescan immediately (query edit, toggles).
    pub(super) fn refresh_find(&mut self, cx: &mut Context<Self>) {
        self.find.signature = None;
        self.sync_find(cx);
        cx.notify();
    }

    pub(super) fn reveal_find_match(&mut self) {
        let Some(range) = self
            .find
            .index
            .and_then(|index| self.find.matches.get(index).cloned())
        else {
            return;
        };
        if let Some(file) = self.active_file_mut() {
            file.cursor = range.start;
        }
        self.reveal_editor_cursor();
    }

    pub(super) fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.sync_find(cx);
        let total = self.find.matches.len();
        if total == 0 {
            return;
        }
        let next = match (self.find.index, forward) {
            (Some(index), true) => (index + 1) % total,
            (Some(index), false) => (index + total - 1) % total,
            (None, true) => 0,
            (None, false) => total - 1,
        };
        self.find.index = Some(next);
        self.reveal_find_match();
        cx.notify();
    }

    pub(super) fn replace_current(&mut self, cx: &mut Context<Self>) {
        self.sync_find(cx);
        let replacement = self.find.replacement.read(cx).value().to_string();
        let query = self.find.query.read(cx).value().to_string();
        let Some(range) = self
            .find
            .index
            .and_then(|index| self.find.matches.get(index).cloned())
        else {
            return;
        };
        let options = SearchOptions {
            case_sensitive: self.find.case_sensitive,
            regex: self.find.regex,
            whole_word: self.find.whole_word,
            preserve_case: self.find.preserve_case,
            ..SearchOptions::default()
        };
        let Some(file) = self.active_file_mut() else {
            return;
        };
        if file.read_only {
            return;
        }
        let updated = match cob_search::replace_at(
            &file.text,
            range.start,
            range.end,
            &query,
            &replacement,
            &options,
        ) {
            Ok(updated) => updated,
            Err(error) => {
                file.error = Some(error.to_string());
                return;
            }
        };
        push_undo(file);
        let replacement_len = updated.len() - (file.text.len() - range.len());
        file.text = updated;
        file.cursor = range.start + replacement_len;
        file.selection_anchor = None;
        file.version = file.version.wrapping_add(1);
        file.tab_preview = false;
        self.refresh_find(cx);
        self.reveal_find_match();
        self.schedule_autosave(cx);
        cx.notify();
    }

    pub(super) fn replace_all(&mut self, cx: &mut Context<Self>) {
        self.sync_find(cx);
        if self.find.matches.is_empty() {
            return;
        }
        let replacement = self.find.replacement.read(cx).value().to_string();
        let query = self.find.query.read(cx).value().to_string();
        let options = SearchOptions {
            case_sensitive: self.find.case_sensitive,
            regex: self.find.regex,
            whole_word: self.find.whole_word,
            preserve_case: self.find.preserve_case,
            ..SearchOptions::default()
        };
        let Some(file) = self.active_file_mut() else {
            return;
        };
        if file.read_only {
            return;
        }
        let (text, count) =
            match cob_search::replace_all_in_text(&file.text, &query, &replacement, &options) {
                Ok(result) => result,
                Err(error) => {
                    file.error = Some(error.to_string());
                    return;
                }
            };
        if count == 0 {
            return;
        }
        push_undo(file);
        // The replacement can change the byte length before the caret, so the
        // old offset may land inside a multi-byte character.
        file.cursor = editor_floor_char_boundary(&text, file.cursor);
        file.text = text;
        file.selection_anchor = None;
        file.version = file.version.wrapping_add(1);
        file.tab_preview = false;
        self.refresh_find(cx);
        self.find.index = None;
        self.schedule_autosave(cx);
        cx.notify();
    }

    /// A small square toggle (case / whole word) in the find bar.
    pub(super) fn find_option_button(
        &self,
        id: &'static str,
        label: &'static str,
        active: bool,
        option: FindOption,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .px_1()
            .py_1()
            .rounded_sm()
            .flex_shrink_0()
            .text_xs()
            .text_color(rgba(if active {
                theme::accent()
            } else {
                theme::muted()
            }))
            .when(active, |this| this.bg(rgba(theme::accent_bg_dim())))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover_strong())))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                match option {
                    FindOption::Case => this.find.case_sensitive = !this.find.case_sensitive,
                    FindOption::Word => this.find.whole_word = !this.find.whole_word,
                    FindOption::Regex => this.find.regex = !this.find.regex,
                    FindOption::PreserveCase => this.find.preserve_case = !this.find.preserve_case,
                }
                this.refresh_find(cx);
            }))
            .child(label)
            .into_any_element()
    }

    pub(super) fn find_nav_button(
        &self,
        id: &'static str,
        glyph: &'static str,
        forward: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .px_1()
            .py_1()
            .rounded_sm()
            .flex_shrink_0()
            .text_xs()
            .text_color(rgba(if enabled {
                theme::text_secondary()
            } else {
                theme::disabled()
            }))
            .when(enabled, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover_strong())))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.find_step(forward, cx);
                    }))
            })
            .child(glyph)
            .into_any_element()
    }

    pub(super) fn render_find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let total = self.find.matches.len();
        let current = self.find.index.map(|index| index + 1).unwrap_or(0);
        let query = self.find.query.read(cx).value().to_string();
        let count = if query.is_empty() {
            String::new()
        } else if let Some(error) = &self.find.error {
            format!("{}: {error}", self.tr("Invalid pattern", "正则无效"))
        } else if total == 0 {
            self.tr("No results", "无结果").to_string()
        } else if total == crate::find::MAX_FIND_MATCHES {
            // The scan stops at the cap; showing a bare number would pretend
            // the list is complete.
            format!("{current}/{total}+")
        } else {
            format!("{current}/{total}")
        };
        let can_replace = total > 0;
        let replace_label = self.tr("Replace", "替换");
        let replace_all_label = self.tr("Replace All", "全部替换");

        let mut bar = div()
            .id("find-bar")
            .absolute()
            .top_2()
            .right_2()
            .w(px(360.0))
            .p_2()
            .rounded_md()
            .bg(rgba(theme::panel_alt()))
            .border_1()
            .border_color(rgba(theme::border_strong()))
            .flex()
            .flex_col()
            .gap_1()
            // The bar sits above the editor pane, which focuses the editor on
            // any click; keep clicks inside it here.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _event, _window, cx| {
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id("find-expand")
                            .w(px(18.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgba(theme::text())))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.find.replace_open = !this.find.replace_open;
                                cx.notify();
                            }))
                            .child(if self.find.replace_open { "▾" } else { "▸" }),
                    )
                    .child(div().flex_1().min_w(px(0.0)).child(self.find.query.clone()))
                    .child(self.find_option_button(
                        "find-case",
                        "Aa",
                        self.find.case_sensitive,
                        FindOption::Case,
                        cx,
                    ))
                    .child(self.find_option_button(
                        "find-word",
                        "ab",
                        self.find.whole_word,
                        FindOption::Word,
                        cx,
                    ))
                    .child(self.find_option_button(
                        "find-regex",
                        ".*",
                        self.find.regex,
                        FindOption::Regex,
                        cx,
                    ))
                    .child(self.find_option_button(
                        "find-preserve",
                        "AB",
                        self.find.preserve_case,
                        FindOption::PreserveCase,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(count),
                    )
                    .child(self.find_nav_button("find-prev", "↑", false, total > 0, cx))
                    .child(self.find_nav_button("find-next", "↓", true, total > 0, cx))
                    .child(
                        div()
                            .id("find-close")
                            .px_1()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgba(theme::text())))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.close_find(window, cx);
                            }))
                            .child("×"),
                    ),
            );
        if self.find.replace_open {
            bar = bar.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().w(px(18.0)).flex_shrink_0())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.find.replacement.clone()),
                    )
                    .child(self.find_text_button(
                        "find-replace-one",
                        replace_label,
                        can_replace,
                        false,
                        cx,
                    ))
                    .child(self.find_text_button(
                        "find-replace-all",
                        replace_all_label,
                        can_replace,
                        true,
                        cx,
                    )),
            );
        }
        bar.into_any_element()
    }

    pub(super) fn find_text_button(
        &self,
        id: &'static str,
        label: String,
        enabled: bool,
        all: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .px_2()
            .py_1()
            .rounded_sm()
            .flex_shrink_0()
            .text_xs()
            .text_color(rgba(if enabled {
                theme::text_secondary()
            } else {
                theme::disabled()
            }))
            .when(enabled, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover_strong())))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if all {
                            this.replace_all(cx);
                        } else {
                            this.replace_current(cx);
                        }
                    }))
            })
            .child(label)
            .into_any_element()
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
        window.focus(&self.editor_focus);
        self.focus_editor_pending = false;
        // The plain editor scrolls through the virtualized list's base handle;
        // the diff view tracks `editor_scroll` directly.
        let (bounds, offset) = {
            let scroll = self.editor_lines_scroll.0.borrow();
            (scroll.base_handle.bounds(), scroll.base_handle.offset())
        };
        let local_x = f32::from(event.position.x - bounds.origin.x) - f32::from(offset.x);
        let local_y = f32::from(event.position.y - bounds.origin.y) - f32::from(offset.y);
        let (line, column) = editor_line_column(local_x, local_y);
        let Some(file) = self.active_file() else {
            return;
        };
        if file.binary || file.read_only {
            return;
        }
        // Clicking a Quick Diff marker in the gutter opens the file's diff.
        let path = file.path.clone();
        let in_gutter = local_x < EDITOR_PADDING + EDITOR_GUTTER;
        let marked = self
            .quick_diff_marks
            .get(&path)
            .is_some_and(|marks| marks.iter().any(|mark| mark.line == line + 1));
        if in_gutter && marked && file.diff.is_none() {
            self.open_diff(&path, None, false, cx);
            return;
        }
        let offset = line_column_offset(&file.text, line, column);
        let shift = event.modifiers.shift;
        let click_count = event.click_count;
        let target = NavPosition { path, line, column };
        self.remember_position(&target);
        if let Some(file) = self.active_file_mut() {
            if click_count >= 2 {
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
        if file.binary || file.read_only {
            return;
        }
        let (bounds, offset) = {
            let scroll = self.editor_lines_scroll.0.borrow();
            (scroll.base_handle.bounds(), scroll.base_handle.offset())
        };
        let local_x = f32::from(event.position.x - bounds.origin.x) - f32::from(offset.x);
        let local_y = f32::from(event.position.y - bounds.origin.y) - f32::from(offset.y);
        let (line, column) = editor_line_column(local_x, local_y);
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
    pub(super) fn reveal_editor_cursor(&self) {
        if let Some(file) = self.active_file() {
            // Diff rows are hunk-aligned, not one child per file line, so the
            // normal line-index scroll would jump to an unrelated row.
            if file.diff.is_some() {
                return;
            }
            let (line, _) = file.cursor_line_column();
            self.editor_lines_scroll
                .scroll_to_item(line, ScrollStrategy::Top);
        }
    }

    pub(super) fn editor_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Key repeat arrives as consecutive key-down events marked `is_held`.
        // Dropping them would make holding Backspace/arrows a no-op; printable
        // repeats still fall through to WM_CHAR, so they are not doubled.
        if self.editor_ime_marked.is_some() {
            return;
        }
        let keystroke = &event.keystroke;
        let ctrl = keystroke.modifiers.control || keystroke.modifiers.platform;
        if ctrl && !event.is_held && keystroke.key.eq_ignore_ascii_case("s") {
            self.save_open_file(false, cx);
            cx.stop_propagation();
            return;
        }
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
            self.schedule_autosave(cx);
            cx.stop_propagation();
            return;
        }
        if ctrl && keystroke.key.eq_ignore_ascii_case("y") {
            if let Some(file) = self.active_file_mut() {
                redo_edit(file);
            }
            self.reveal_editor_cursor();
            cx.notify();
            self.schedule_autosave(cx);
            cx.stop_propagation();
            return;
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
        if !matches!(
            key,
            "left"
                | "right"
                | "up"
                | "down"
                | "home"
                | "end"
                | "backspace"
                | "delete"
                | "enter"
                | "tab"
        ) {
            // Don't consume printable keys: the platform translates them into
            // WM_CHAR, which reaches the input handler (and IME).
            return;
        }
        let edit = matches!(key, "backspace" | "delete" | "enter" | "tab");
        // Where a shift-extended selection starts when none is active yet.
        let anchor_before = file.selection_anchor.unwrap_or(file.cursor);
        match key {
            "left" => {
                if !shift && let Some(range) = file.selection_range() {
                    file.cursor = range.start;
                } else if let Some((index, _)) = file.text[..file.cursor].char_indices().next_back()
                {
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
                } else if let Some((index, _)) = file.text[..file.cursor].char_indices().next_back()
                {
                    push_undo(file);
                    file.text.remove(index);
                    file.cursor = index;
                    file.selection_anchor = None;
                    file.version = file.version.wrapping_add(1);
                    file.tab_preview = false;
                }
            }
            "delete" => {
                if let Some(range) = file.selection_range() {
                    replace_editor_text(file, range, "", true);
                } else if let Some(ch) = file.text[file.cursor..].chars().next() {
                    let end = file.cursor + ch.len_utf8();
                    push_undo(file);
                    file.text.replace_range(file.cursor..end, "");
                    file.selection_anchor = None;
                    file.version = file.version.wrapping_add(1);
                    file.tab_preview = false;
                }
            }
            "enter" => {
                if let Some(range) = file.selection_range() {
                    replace_editor_text(file, range, "\n", true);
                } else {
                    push_undo(file);
                    // The buffer is always LF; `write_file_encoded` restores the
                    // file's CRLF/CR when saving.
                    file.text.insert(file.cursor, '\n');
                    file.cursor += 1;
                    file.selection_anchor = None;
                    file.version = file.version.wrapping_add(1);
                    file.tab_preview = false;
                }
            }
            "tab" => {
                if let Some(range) = file.selection_range() {
                    replace_editor_text(file, range, "  ", true);
                } else {
                    push_undo(file);
                    file.text.insert_str(file.cursor, "  ");
                    file.cursor += 2;
                    file.selection_anchor = None;
                    file.version = file.version.wrapping_add(1);
                    file.tab_preview = false;
                }
            }
            _ => return,
        }
        if !edit {
            if shift {
                file.selection_anchor = Some(anchor_before);
            } else {
                file.selection_anchor = None;
            }
        }
        file.error = None;
        cx.notify();
        self.reveal_editor_cursor();
        self.schedule_autosave(cx);
        let _ = window;
        cx.stop_propagation();
    }

    fn editor_select_all(&mut self, cx: &mut Context<Self>) {
        if let Some(file) = self.active_file_mut() {
            if file.binary || file.read_only {
                return;
            }
            file.selection_anchor = Some(0);
            file.cursor = file.text.len();
            cx.notify();
        }
    }

    /// Copy the selection, or the current line when there is no selection.
    fn editor_copy(&mut self, cx: &mut Context<Self>) {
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
        self.schedule_autosave(cx);
        cx.notify();
    }

    fn editor_paste(&mut self, cx: &mut Context<Self>) {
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
        self.schedule_autosave(cx);
        cx.notify();
    }

    pub(super) fn editor_replace_ime_range(
        &mut self,
        range: Range<usize>,
        text: &str,
        record_history: bool,
    ) -> Option<Range<usize>> {
        let file = self.active_file_mut()?;
        if file.binary || file.read_only {
            return None;
        }
        Some(replace_editor_text(file, range, text, record_history))
    }

    pub(super) fn inline_edit_cell(&self, input: Entity<TextField>) -> AnyElement {
        div()
            .flex_1()
            .min_w(px(0.0))
            .child(input)
            .into_any_element()
    }

    /// Build one fixed-height row of the virtualized plain-text editor.
    /// `uniform_list` only asks for the visible slice, so this stays cheap even
    /// for a buffer at the 5000-line cap.
    fn editor_line_element(
        &self,
        file: &OpenFile,
        index: usize,
        range: &Range<usize>,
        cursor_line: usize,
        current_match: Option<&Range<usize>>,
        min_row_width: f32,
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
        let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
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
                    highlights.push((
                        found.start - range.start..found.end - range.start,
                        find::highlight(Some(found) == current_match),
                    ));
                }
            }
        }
        if let Some(selected) = selected {
            highlights.push((selected, selection_highlight()));
        }
        // A clipped line only paints the part it lays out; ranges that reach
        // past the cut would make `StyledText` index outside the string.
        for (highlight, _) in &mut highlights {
            highlight.start = highlight.start.min(line_len);
            highlight.end = highlight.end.min(line_len);
        }
        highlights.retain(|(highlight, _)| !highlight.is_empty());
        highlights.sort_by_key(|(range, _)| range.start);
        // Marks are stored sorted and deduped by line.
        let quick_diff = self.quick_diff_marks.get(&file.path).and_then(|marks| {
            let at = marks.partition_point(|mark| mark.line < index + 1);
            marks
                .get(at)
                .filter(|mark| mark.line == index + 1)
                .map(|mark| mark.kind)
        });
        let gutter = div()
            .w(px(EDITOR_GUTTER))
            .flex_shrink_0()
            .pr_2()
            .text_right()
            .text_xs()
            .text_color(rgba(theme::dim()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .child({
                        let mut marker = div().w(px(3.0)).h(px(14.0)).flex_shrink_0();
                        if let Some(kind) = quick_diff {
                            marker = marker.bg(rgba(match kind {
                                QuickDiffKind::Added => theme::info(),
                                QuickDiffKind::Modified => theme::warn(),
                                QuickDiffKind::Deleted => theme::danger(),
                            }));
                        }
                        marker
                    })
                    .child(line_no),
            );
        if active {
            let (_, cursor_col) = file.cursor_line_column();
            let cursor_byte = line
                .char_indices()
                .nth(cursor_col)
                .map(|(offset, _)| offset)
                .unwrap_or(line.len());
            let before = line[..cursor_byte].to_string();
            let after = line[cursor_byte..].to_string();
            let before_highlights = find::clip(&highlights, 0, cursor_byte);
            let after_highlights = find::clip(&highlights, cursor_byte, line.len());
            div()
                .flex()
                .h(px(EDITOR_LINE_HEIGHT))
                .min_w(px(min_row_width))
                .child(gutter)
                .child(
                    div()
                        .flex()
                        .text_xs()
                        .text_color(rgba(theme::text()))
                        .whitespace_nowrap()
                        .child(StyledText::new(before).with_highlights(before_highlights))
                        .child(div().w(px(2.0)).h(px(15.0)).bg(rgba(theme::accent())))
                        .child(StyledText::new(after).with_highlights(after_highlights))
                        .when(clipped, |this| {
                            this.child(div().text_color(rgba(theme::dim())).child("…"))
                        })
                        .when(newline_selected, |this| {
                            this.child(div().w(px(6.0)).h(px(15.0)).bg(rgba(theme::selection_bg())))
                        }),
                )
                .into_any_element()
        } else if highlights.is_empty() {
            div()
                .flex()
                .h(px(EDITOR_LINE_HEIGHT))
                .min_w(px(min_row_width))
                .child(gutter)
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(theme::text_secondary()))
                        .whitespace_nowrap()
                        .child(if clipped {
                            format!("{line}…")
                        } else {
                            line.to_string()
                        })
                        .when(newline_selected, |this| {
                            this.child(div().w(px(6.0)).h(px(15.0)).bg(rgba(theme::selection_bg())))
                        }),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .h(px(EDITOR_LINE_HEIGHT))
                .min_w(px(min_row_width))
                .child(gutter)
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(theme::text_secondary()))
                        .whitespace_nowrap()
                        .child(StyledText::new(line.to_string()).with_highlights(highlights))
                        .when(clipped, |this| {
                            this.child(div().text_color(rgba(theme::dim())).child("…"))
                        })
                        .when(newline_selected, |this| {
                            this.child(div().w(px(6.0)).h(px(15.0)).bg(rgba(theme::selection_bg())))
                        }),
                )
                .into_any_element()
        }
    }

    pub(super) fn render_editor_fullscreen(
        &self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
            .bg(rgba(theme::bg()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, _cx| {
                    window.focus(&this.editor_focus);
                    this.focus_editor_pending = false;
                }),
            )
            .child(self.render_editor(width, window, cx))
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
            .child(div().w(px(SPLITTER_WIDTH)).h_full().flex_shrink_0())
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
                    .bg(rgba(theme::editor_bg()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, window, _cx| {
                            window.focus(&this.editor_focus);
                            this.focus_editor_pending = false;
                        }),
                    )
                    .child(self.render_editor(width, window, cx)),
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
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .w(px(SPLITTER_WIDTH))
                            .h_full()
                            .bg(rgba(theme::border_strong()))
                            .group_hover(splitter_group, |style| {
                                style.bg(rgba(theme::accent_border()))
                            }),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn render_editor(
        &self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Borrow, never clone: an `OpenFile` owns the buffer and up to 100
        // undo snapshots of it, so cloning one per frame copies the whole
        // editing history.
        let Some(file) = self.active_file() else {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgba(theme::muted()))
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
                div()
                    .id(SharedString::from(format!("editor-tab-{index}")))
                    .h_full()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_1()
                    .border_r_1()
                    .border_color(rgba(theme::border()))
                    .cursor_pointer()
                    .when(active, |this| this.bg(rgba(theme::selected())))
                    .hover(|style| style.bg(rgba(theme::hover())))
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
                                theme::text()
                            } else if tab.tab_preview {
                                theme::dim()
                            } else {
                                theme::muted()
                            }))
                            .child(label),
                    )
                    .when(modified, |this| {
                        this.child(div().text_xs().text_color(rgba(theme::accent())).child("●"))
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("editor-tab-close-{index}")))
                            .px_1()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .hover(|style| style.text_color(rgba(theme::text())))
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
            .h(px(26.0))
            .w_full()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .overflow_hidden()
            .border_b_1()
            .border_color(rgba(theme::border()))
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
                    .on_scroll_wheel(cx.listener(
                        |this, event: &gpui::ScrollWheelEvent, _window, cx| {
                            // A vertical wheel over the tab strip scrolls it
                            // sideways, like VS Code; horizontal deltas work too.
                            let delta = event.delta.pixel_delta(px(20.0));
                            let handle = &this.editor_tabs_scroll;
                            let offset = handle.offset();
                            let max_x = f32::from(handle.max_offset().width);
                            let next =
                                (f32::from(offset.x) + f32::from(delta.x) + f32::from(delta.y))
                                    .clamp(-max_x, 0.0);
                            handle.set_offset(Point {
                                x: px(next),
                                y: px(0.0),
                            });
                            cx.stop_propagation();
                            cx.notify();
                        },
                    ))
                    .children(editor_tabs),
            )
            .child(
                div()
                    .id("editor-tabs-menu")
                    .h_full()
                    .px_2()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .border_l_1()
                    .border_color(rgba(theme::border()))
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(rgba(theme::hover()))
                            .text_color(rgba(theme::text()))
                    })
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
            );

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
                .child(body)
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
            .border_color(rgba(theme::border()))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .text_sm()
                    .text_color(rgba(theme::text()))
                    .child(file.path.clone()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(format!(
                        "{} · {} B · {}",
                        file.language,
                        file.size,
                        if file.read_only {
                            self.tr("read-only", "只读")
                        } else if file.conflict.is_some() {
                            self.tr("conflict", "有冲突")
                        } else if dirty {
                            self.tr("saving…", "保存中…")
                        } else {
                            self.tr("saved", "已保存")
                        }
                    )),
            )
            .children(image_controls)
            .when(file.language == "markdown" && !file.binary, |this| {
                this.child(
                    div()
                        .id("editor-preview-toggle")
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .text_xs()
                        .text_color(rgba(if file.preview {
                            theme::accent()
                        } else {
                            theme::muted()
                        }))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(theme::accent_bg())))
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
                div()
                    .id("editor-fullscreen")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::accent()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::accent_bg())))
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
                div()
                    .id("close-file")
                    .px_1()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme::text())))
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
                    .text_color(rgba(theme::muted()))
                    .child(format!(
                        "binary file · {} B · {}",
                        file.size,
                        display_path(&file.abs_path)
                    ))
                    .into_any_element()
            }
        } else if file.preview {
            self.render_markdown_preview(file, width)
        } else {
            let lines = self.editor_line_index(file);
            let line_count = lines.len();
            let hidden_lines = lines.hidden_lines;
            let total_lines = line_count + hidden_lines;
            let min_row_width = EDITOR_GUTTER + lines.max_columns as f32 * EDITOR_CHAR_WIDTH;
            let processor = cx.processor(move |this, range: Range<usize>, _window, _cx| {
                let mut items = Vec::with_capacity(range.len());
                let Some(file) = this.active_file() else {
                    return items;
                };
                let (cursor_line, _) = file.cursor_line_column();
                let current_match = this
                    .find
                    .index
                    .and_then(|index| this.find.matches.get(index));
                for index in range {
                    if let Some(line_range) = lines.ranges.get(index) {
                        items.push(this.editor_line_element(
                            file,
                            index,
                            line_range,
                            cursor_line,
                            current_match,
                            min_row_width,
                        ));
                    }
                }
                items
            });
            div()
                .id("editor-body")
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .font_family(TERMINAL_FONT_FAMILY)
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
                            .text_color(rgba(theme::warn()))
                            .bg(rgba(theme::warn_bg()))
                            .child(format!(
                                "{} {line_count} / {total_lines} {}",
                                self.tr("Showing the first", "仅显示前"),
                                self.tr(
                                    "lines; rendering is capped for very large files.",
                                    "行；超大文件会限制编辑器渲染。"
                                )
                            )),
                    )
                })
                .child(
                    uniform_list("editor-lines", line_count, processor)
                        .flex_1()
                        .w_full()
                        .min_h(px(0.0))
                        .p_2()
                        .with_horizontal_sizing_behavior(
                            ListHorizontalSizingBehavior::Unconstrained,
                        )
                        .track_scroll(self.editor_lines_scroll.clone()),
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
                        .text_color(rgba(theme::warn()))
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
                        .bg(rgba(theme::danger_bg()))
                        .text_xs()
                        .text_color(rgba(theme::danger_text()))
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
                        .border_color(rgba(theme::border()))
                        .flex()
                        .items_center()
                        .gap_2()
                        .bg(rgba(theme::warn_bg()))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgba(theme::warn()))
                                .child(format!(
                                    "changed on disk ({} B, mtime {}, etag {})",
                                    conflict.size, conflict.mtime, conflict.current_etag
                                )),
                        )
                        .child(
                            div()
                                .id("conflict-reload")
                                .px_2()
                                .py_1()
                                .text_xs()
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.reload_active_file(cx);
                                    cx.notify();
                                }))
                                .child(self.tr("Reload", "重新加载")),
                        )
                        .child(
                            div()
                                .id("conflict-force")
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(rgba(theme::danger()))
                                .cursor_pointer()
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
                        .border_color(rgba(theme::border()))
                        .flex()
                        .items_center()
                        .gap_2()
                        .bg(rgba(theme::warn_bg()))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(rgba(theme::warn()))
                                .child(message),
                        )
                        .when(!deleted, |this| {
                            this.child(
                                div()
                                    .id("external-reload")
                                    .px_2()
                                    .py_1()
                                    .text_xs()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.reload_active_from_disk(cx);
                                    }))
                                    .child(self.tr("Reload", "重新加载")),
                            )
                        })
                        .child(
                            div()
                                .id("external-keep")
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(rgba(theme::accent()))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    if let Some(file) = this.active_file_mut() {
                                        file.external_change = None;
                                    }
                                    cx.notify();
                                }))
                                .child(self.tr("Keep", "保留")),
                        )
                        .child(
                            div()
                                .id("external-save")
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(rgba(theme::danger()))
                                .cursor_pointer()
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

    /// Header for the side-by-side diff tab: file identity, change navigation,
    /// per-file discard, fullscreen and close.
    pub(super) fn render_diff_header(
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
        let old_label = if diff.old_exists {
            if staged {
                self.tr("HEAD", "HEAD")
            } else {
                self.tr("Index", "暂存区")
            }
        } else {
            self.tr("(empty)", "（空）")
        };
        let new_label = if diff.new_exists {
            if staged {
                self.tr("Index", "暂存区")
            } else {
                self.tr("Working tree", "工作区")
            }
        } else {
            self.tr("(deleted)", "（已删除）")
        };
        let stats = format!("+{} −{}", diff.additions, diff.deletions);
        let busy_label = busy.then(|| self.tr("applying…", "正在应用…"));

        div()
            .flex()
            .flex_col()
            .min_w(px(0.0))
            .overflow_hidden()
            .border_b_1()
            .border_color(rgba(theme::border()))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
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
                                    .text_color(rgba(theme::text()))
                                    .child(diff.path.clone()),
                            )
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .text_xs()
                                    .text_color(rgba(theme::muted()))
                                    .child(format!("{old_label} → {new_label} · {stats}")),
                            ),
                    )
                    .when(busy_label.is_some(), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(rgba(theme::accent()))
                                .child(busy_label.clone().unwrap_or_default()),
                        )
                    })
                    .when(total > 0, |this| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .id("diff-prev")
                                        .px_1()
                                        .rounded_sm()
                                        .text_xs()
                                        .text_color(rgba(theme::muted()))
                                        .cursor_pointer()
                                        .hover(|style| {
                                            style
                                                .bg(rgba(theme::hover()))
                                                .text_color(rgba(theme::text()))
                                        })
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
                                        .text_color(rgba(theme::text_secondary()))
                                        .child(format!("{current} / {total}")),
                                )
                                .child(
                                    div()
                                        .id("diff-next")
                                        .px_1()
                                        .rounded_sm()
                                        .text_xs()
                                        .text_color(rgba(theme::muted()))
                                        .cursor_pointer()
                                        .hover(|style| {
                                            style
                                                .bg(rgba(theme::hover()))
                                                .text_color(rgba(theme::text()))
                                        })
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.diff_nav(1, cx);
                                        }))
                                        .child("↓"),
                                ),
                        )
                    })
                    .when(
                        self.diff_revert_undo
                            .as_ref()
                            .is_some_and(|undo| undo.matches(&diff.path, staged)),
                        |this| {
                            this.child(
                                div()
                                    .id("diff-undo-revert")
                                    .px_1()
                                    .rounded_sm()
                                    .text_xs()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .hover(|style| style.bg(rgba(theme::accent_bg())))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.diff_undo_revert(cx);
                                    }))
                                    .child(self.tr("Undo revert", "撤销还原")),
                            )
                        },
                    )
                    .child(
                        div()
                            .id("diff-fullscreen")
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .text_xs()
                            .text_color(rgba(theme::accent()))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgba(theme::accent_bg())))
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
                        div()
                            .id("diff-close")
                            .px_1()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .cursor_pointer()
                            .hover(|style| style.text_color(rgba(theme::text())))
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
                        .bg(rgba(theme::danger_bg()))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_xs()
                                .text_color(rgba(theme::danger_text()))
                                .child(error.clone().unwrap_or_default()),
                        )
                        .child(
                            div()
                                .id("diff-reload")
                                .text_xs()
                                .text_color(rgba(theme::accent()))
                                .cursor_pointer()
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
                        .text_color(rgba(theme::danger_text()))
                        .bg(rgba(theme::danger_bg()))
                        .child(file.error.clone().unwrap_or_default()),
                )
            })
            .when(file.conflict.is_some(), |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgba(theme::warn()))
                        .bg(rgba(theme::warn_bg()))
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
    pub(super) fn render_diff_body(
        &self,
        view: &Rc<RefCell<DiffView>>,
        file: &OpenFile,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let borrowed = view.borrow();
        let diff = &borrowed.diff;
        let staged = diff.staged;
        let editable = !file.read_only && !file.binary && !file.truncated;
        let old_label = if diff.old_exists {
            if staged {
                self.tr("HEAD", "HEAD")
            } else {
                self.tr("Index", "暂存区")
            }
        } else {
            self.tr("(empty)", "（空）")
        };
        let new_label = if diff.new_exists {
            if staged {
                self.tr("Index", "暂存区")
            } else {
                self.tr("Working tree", "工作区")
            }
        } else {
            self.tr("(deleted)", "（已删除）")
        };

        if diff.binary {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgba(theme::muted()))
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
                .text_color(rgba(theme::warn()))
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
                .text_color(rgba(theme::muted()))
                .child(self.tr("no textual changes", "没有文本更改"))
                .into_any_element();
        }

        let column_header = div()
            .flex()
            .h(px(22.0))
            .flex_shrink_0()
            .items_center()
            .border_b_1()
            .border_color(rgba(theme::border()))
            .bg(rgba(theme::panel_alt()))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .px_2()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(old_label),
            )
            .child(div().w(px(24.0)).flex_shrink_0())
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .px_2()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(new_label),
            );

        // Flattening walks every hunk and pushes one row per diff line, so the
        // list is reused until the diff or the expanded gaps change.
        let revision = borrowed.rows_revision;
        let cached = {
            let cache = self.diff_rows_cache.borrow();
            cache
                .as_ref()
                .filter(|(cached_view, cached_revision, _)| {
                    Rc::ptr_eq(cached_view, view) && *cached_revision == revision
                })
                .map(|(_, _, rows)| rows.clone())
        };
        let rows = match cached {
            Some(rows) => rows,
            None => {
                let rows = Rc::new(diff_list_rows(diff, &borrowed.expanded_gaps));
                *self.diff_rows_cache.borrow_mut() = Some((view.clone(), revision, rows.clone()));
                rows
            }
        };
        let row_count = rows.len();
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
            // The diff caret is shown for the active tab even while the OS
            // window focus is on another pane; clicking a right-side row sets
            // it.
            let cursor = if editable {
                let (line, column) = file.cursor_line_column();
                Some((line + 1, column))
            } else {
                None
            };
            for index in range {
                if let Some(entry) = rows.get(index) {
                    items.push(this.render_diff_list_row(
                        &view_for_rows,
                        *entry,
                        working,
                        cursor,
                        editable,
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
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, window, _cx| {
                            window.focus(&this.editor_focus);
                            this.focus_editor_pending = false;
                        }),
                    )
                    .on_key_down(cx.listener(Self::editor_key))
                    // Shift+wheel (or a horizontal trackpad swipe) pans both
                    // diff halves; rows are clipped, so without this a long
                    // line can never be read.
                    .on_scroll_wheel(cx.listener(
                        |this, event: &gpui::ScrollWheelEvent, _window, cx| {
                            let delta = match event.delta {
                                ScrollDelta::Pixels(delta) => {
                                    if event.modifiers.shift {
                                        -f32::from(delta.y)
                                    } else {
                                        f32::from(delta.x)
                                    }
                                }
                                ScrollDelta::Lines(delta) => {
                                    if event.modifiers.shift {
                                        -delta.y * 40.0
                                    } else {
                                        delta.x * 40.0
                                    }
                                }
                            };
                            if delta == 0.0 {
                                return;
                            }
                            let Some(view) = this.active_file().and_then(|file| file.diff.clone())
                            else {
                                return;
                            };
                            let mut view = view.borrow_mut();
                            let next = (view.h_scroll - delta).max(0.0);
                            if next != view.h_scroll {
                                view.h_scroll = next;
                                cx.notify();
                            }
                            cx.stop_propagation();
                        },
                    ))
                    .font_family(TERMINAL_FONT_FAMILY)
                    .child(
                        uniform_list("diff-rows", row_count, processor)
                            .size_full()
                            .track_scroll(self.diff_scroll.clone()),
                    ),
            )
            .into_any_element()
    }

    /// Render one flattened diff row without building the rest of the list.
    fn render_diff_list_row(
        &self,
        view: &Rc<RefCell<DiffView>>,
        entry: DiffListRow,
        working: (&str, &EditorLineIndex),
        cursor: Option<(usize, usize)>,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match entry {
            DiffListRow::GapToggle { gap_index, count } => {
                let expanded = view.borrow().expanded_gaps.contains(&gap_index);
                self.render_diff_gap_toggle(view, gap_index, count, expanded, cx)
            }
            DiffListRow::Context { old_line, new_line } => {
                let borrowed = view.borrow();
                diff_context_row(
                    old_line + 1,
                    new_line + 1,
                    borrowed.diff.old_lines.get(old_line),
                    borrowed.diff.new_lines.get(new_line),
                )
            }
            DiffListRow::Line {
                row_index,
                revert_hunk,
            } => {
                let borrowed = view.borrow();
                let row = &borrowed.diff.rows[row_index];
                self.render_diff_row(view, row, revert_hunk, working, cursor, editable, cx)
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
        div()
            .id(SharedString::from(format!("diff-gap-toggle-{gap_index}")))
            .h(px(18.0))
            .flex_shrink_0()
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .bg(rgba(theme::panel_alt()))
            .text_xs()
            .text_color(rgba(theme::muted()))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(theme::hover())))
            .on_click(cx.listener(move |_this, _event, _window, cx| {
                let mut borrowed = gap_view.borrow_mut();
                if !borrowed.expanded_gaps.remove(&gap_index) {
                    borrowed.expanded_gaps.insert(gap_index);
                }
                borrowed.rows_revision = borrowed.rows_revision.wrapping_add(1);
                drop(borrowed);
                cx.notify();
            }))
            .child(label)
            .into_any_element()
    }

    pub(super) fn render_diff_row(
        &self,
        view: &Rc<RefCell<DiffView>>,
        row: &DiffRow,
        revert_hunk: Option<usize>,
        working: (&str, &EditorLineIndex),
        cursor: Option<(usize, usize)>,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let removed = matches!(row.kind, DiffRowKind::Removed | DiffRowKind::Modified);
        let added = matches!(row.kind, DiffRowKind::Added | DiffRowKind::Modified);
        let left_color = if removed {
            theme::danger_text()
        } else {
            theme::text_secondary()
        };
        let right_color = if added {
            theme::success_text()
        } else {
            theme::text_secondary()
        };
        let left_bg = removed.then(|| theme::diff_removed_bg());
        let right_bg = added.then(|| theme::diff_added_bg());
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
                (!old_range.is_empty()).then(|| (old_range, theme::diff_removed_highlight_bg()));
            let right =
                (!new_range.is_empty()).then(|| (new_range, theme::diff_added_highlight_bg()));
            (left, right)
        } else {
            (None, None)
        };
        let left_content = diff_span_text(left_text, left_highlight, left_color);
        let active_cursor = cursor.filter(|(line, _)| row.new_line == Some(*line));
        let right_content = if let Some((_, column)) = active_cursor {
            diff_cursor_text(right_text, column, right_color)
        } else {
            diff_span_text(right_text, right_highlight, right_color)
        };
        let click_line = row.new_line;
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
            .child(diff_gutter(row.old_line, removed))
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
                            .child(left_content),
                    ),
            );
        let right = div()
            .flex()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_hidden()
            .when_some(right_bg, |this, color| this.bg(rgba(color)))
            .child(diff_gutter(row.new_line, added))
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
                            .child(right_content),
                    ),
            )
            .when(editable, |this| {
                this.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        let Some(line) = click_line else {
                            return;
                        };
                        let bounds = {
                            let scroll = this.diff_scroll.0.borrow();
                            scroll.base_handle.bounds()
                        };
                        let Some(file) = this.active_file_mut() else {
                            return;
                        };
                        let width = f32::from(bounds.size.width);
                        let text_left =
                            f32::from(bounds.origin.x) + (width - 24.0) * 0.5 + 24.0 + 38.0;
                        // Keep the caret inside the visible half even when the
                        // font's real advance is a little wider than our
                        // estimate; otherwise long lines park it past the clip.
                        let right_width = ((width - 24.0) * 0.5 - 38.0).max(EDITOR_CHAR_WIDTH);
                        let visible_columns =
                            ((right_width - 10.0).max(0.0) / EDITOR_CHAR_WIDTH).floor() as usize;
                        // The text is shifted left by the horizontal scroll
                        // offset, so a click maps back by adding it.
                        let max_column =
                            visible_columns + (h_scroll / EDITOR_CHAR_WIDTH).floor() as usize;
                        let column = ((((f32::from(event.position.x) - text_left + h_scroll)
                            .max(0.0))
                            / EDITOR_CHAR_WIDTH)
                            .round() as usize)
                            .min(max_column);
                        let line_chars = file
                            .text
                            .split('\n')
                            .nth(line.saturating_sub(1))
                            .map(|text| text.chars().count())
                            .unwrap_or(0);
                        file.cursor =
                            line_column_offset(&file.text, line - 1, column.min(line_chars));
                        window.focus(&this.editor_focus);
                        this.focus_editor_pending = false;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
            });

        let middle = match revert_hunk {
            Some(hunk_index) => {
                let revert_view = view.clone();
                div()
                    // The element belongs to this specific diff view, not to
                    // a tab position that can change between frames.
                    .id(SharedString::from(format!(
                        "diff-revert-{:p}-{hunk_index}",
                        Rc::as_ptr(view)
                    )))
                    .w(px(24.0))
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(rgba(theme::accent()))
                    .cursor_pointer()
                    .hover(|style| style.text_color(rgba(theme::danger())))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.diff_revert_hunk(&revert_view, hunk_index, cx);
                    }))
                    .child("→")
                    .into_any_element()
            }
            None => div()
                .w(px(24.0))
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(px(1.0)).h_full().bg(rgba(theme::border_soft())))
                .into_any_element(),
        };

        div()
            .flex()
            .h(px(18.0))
            .flex_shrink_0()
            .w_full()
            .child(left)
            .child(middle)
            .child(right)
            .into_any_element()
    }

    /// Zoom controls shown in the editor header while an image is open.
    pub(super) fn image_zoom_controls(
        &self,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = match self.active_file().and_then(|file| file.image_zoom) {
            Some(zoom) => format!("{:.0}%", zoom * 100.0),
            None => self.tr("Fit", "适应"),
        };
        let metrics_out = metrics.clone();
        let metrics_in = metrics.clone();
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id("image-zoom-out")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.image_zoom_by(1.0 / IMAGE_ZOOM_BUTTON_STEP, &metrics_out, cx);
                    }))
                    .child("−"),
            )
            .child(
                div()
                    .w(px(42.0))
                    .text_center()
                    .text_xs()
                    .text_color(rgba(theme::text_secondary()))
                    .child(label),
            )
            .child(
                div()
                    .id("image-zoom-in")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.image_zoom_by(IMAGE_ZOOM_BUTTON_STEP, &metrics_in, cx);
                    }))
                    .child("+"),
            )
            .child(
                div()
                    .id("image-zoom-actual")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.image_set_zoom(Some(1.0), cx);
                    }))
                    .child("1:1"),
            )
            .child(
                div()
                    .id("image-zoom-fit")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(theme::hover())))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.image_set_zoom(None, cx);
                    }))
                    .child(self.tr("Fit", "适应")),
            )
            .into_any_element()
    }

    /// Shown instead of the image viewer when decoding would exceed the
    /// preview bounds. The asset loader is never called in this state, so the
    /// bitmap is not decoded at all.
    pub(super) fn render_image_limit(&self, limit: ImageLimit) -> AnyElement {
        let detail = match limit {
            ImageLimit::Bytes(bytes) => format!(
                "{} {:.1} MB.",
                self.tr(
                    "The image is larger than the 32 MB preview limit:",
                    "图片超过 32 MB 的预览上限："
                ),
                bytes as f64 / (1024.0 * 1024.0)
            ),
            ImageLimit::Pixels { width, height } => format!(
                "{} {width} × {height}.",
                self.tr(
                    "The image is larger than the 32-megapixel preview limit:",
                    "图片超过 3200 万像素的预览上限："
                )
            ),
            ImageLimit::Unreadable => self
                .tr(
                    "The image header could not be read, so it will not be previewed. Open it in an external program.",
                    "无法读取图片头，已拒绝预览；请用外部程序打开。",
                )
                .to_string(),
        };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .px_4()
            .child(
                div()
                    .text_sm()
                    .text_color(rgba(theme::warn()))
                    .child(detail),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(theme::muted()))
                    .child(self.tr("Open it in an external viewer.", "请用外部程序打开。")),
            )
            .into_any_element()
    }

    /// The image body. A canvas is used instead of `gpui::img()` so the bitmap
    /// can be fitted to the available rectangle (and zoomed/panned) instead of
    /// being laid out at its native pixel size.
    pub(super) fn render_image_viewer(
        &self,
        file: &OpenFile,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = file.abs_path.clone();
        let source_path = file.path.clone();
        let is_svg = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"));
        let zoom = file.image_zoom;
        let pan = (f32::from(file.image_pan.x), f32::from(file.image_pan.y));
        let metrics_prepaint = metrics.clone();
        let metrics_paint = metrics.clone();
        let metrics_wheel = metrics.clone();
        let metrics_drag = metrics.clone();
        let animation = self.image_animation.clone();

        let canvas = canvas(
            move |bounds, window, cx| {
                let resource = Resource::from(path.clone());
                let data = window.use_asset::<ImgResourceLoader>(&resource, cx);
                if let Some(Ok(data)) = &data {
                    let natural = {
                        let size = data.size(0);
                        let factor = if is_svg { IMAGE_SVG_SUPERSAMPLE } else { 1.0 };
                        (
                            i32::from(size.width) as f32 / factor,
                            i32::from(size.height) as f32 / factor,
                        )
                    };
                    let viewport = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                    let scale = match zoom {
                        Some(zoom) => zoom.clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE),
                        None => image_fit_scale(viewport, natural),
                    };
                    let content = (natural.0 * scale, natural.1 * scale);
                    let (pan_x, pan_y) = image_clamp_pan(pan, content, viewport);
                    metrics_prepaint.set(ImageViewerMetrics {
                        left: f32::from(bounds.origin.x),
                        top: f32::from(bounds.origin.y),
                        width: viewport.0,
                        height: viewport.1,
                        natural_width: natural.0,
                        natural_height: natural.1,
                        scale,
                        pan_x,
                        pan_y,
                        loaded: true,
                    });
                }
                data
            },
            move |bounds, data, window, _cx| {
                let Some(Ok(data)) = data else {
                    return;
                };
                let frame_metrics = metrics_paint.get();
                if frame_metrics.natural_width <= 0.0 || frame_metrics.natural_height <= 0.0 {
                    return;
                }
                let width = frame_metrics.natural_width * frame_metrics.scale;
                let height = frame_metrics.natural_height * frame_metrics.scale;
                let x = f32::from(bounds.origin.x)
                    + (f32::from(bounds.size.width) - width) * 0.5
                    + frame_metrics.pan_x;
                let y = f32::from(bounds.origin.y)
                    + (f32::from(bounds.size.height) - height) * 0.5
                    + frame_metrics.pan_y;
                let frame = image_frame_index(&animation, &source_path, &data, window);
                let _ = window.paint_image(
                    Bounds::new(
                        Point { x: px(x), y: px(y) },
                        Size::new(px(width), px(height)),
                    ),
                    Corners::default(),
                    data,
                    frame,
                    false,
                );
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        div()
            .id("image-viewer")
            .relative()
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .overflow_hidden()
            .cursor(if self.image_drag_origin.is_some() {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .on_scroll_wheel(cx.listener(move |this, event, _window, cx| {
                this.image_on_wheel(event, &metrics_wheel, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    if event.click_count >= 2 {
                        // Double click is the usual "back to fit" gesture.
                        this.image_set_zoom(None, cx);
                        this.image_drag_origin = None;
                    } else {
                        this.image_drag_origin = this
                            .active_file()
                            .map(|file| (event.position, file.image_pan));
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.image_drag_origin.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.image_drag_origin.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_drag(ImagePanDrag, |_, _, _, cx| cx.new(|_| ImagePanGhost))
            .on_drag_move::<ImagePanDrag>(cx.listener(
                move |this, event: &gpui::DragMoveEvent<ImagePanDrag>, _window, cx| {
                    this.image_on_drag(event.event.position, &metrics_drag, cx);
                },
            ))
            .child(canvas)
            .into_any_element()
    }

    /// Ctrl+wheel zooms around the pointer; a plain wheel pans a zoomed image.
    pub(super) fn image_on_wheel(
        &mut self,
        event: &gpui::ScrollWheelEvent,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) {
        let metrics = metrics.get();
        if metrics.natural_width <= 0.0
            || metrics.natural_height <= 0.0
            || metrics.width <= 0.0
            || metrics.height <= 0.0
        {
            return;
        }
        let viewport = (metrics.width, metrics.height);
        // Several notches can arrive between two frames. The painted metrics
        // are one frame old, so take the live zoom/pan from the file and only
        // use the painted metrics for the bitmap size and the viewer bounds.
        let (current_scale, stored_pan) = match self.active_file() {
            Some(file) => (
                file.image_zoom.unwrap_or(metrics.scale),
                (f32::from(file.image_pan.x), f32::from(file.image_pan.y)),
            ),
            None => (metrics.scale, (metrics.pan_x, metrics.pan_y)),
        };
        let content = (
            metrics.natural_width * current_scale,
            metrics.natural_height * current_scale,
        );
        let base_pan = image_clamp_pan(stored_pan, content, viewport);
        let (delta_x, delta_y) = match event.delta {
            ScrollDelta::Lines(delta) => (f32::from(delta.x) * 20.0, f32::from(delta.y) * 20.0),
            ScrollDelta::Pixels(delta) => (f32::from(delta.x), f32::from(delta.y)),
        };
        if event.modifiers.control {
            if delta_y == 0.0 {
                return;
            }
            let notches = match event.delta {
                ScrollDelta::Lines(delta) => f32::from(delta.y) / 3.0,
                ScrollDelta::Pixels(delta) => f32::from(delta.y) / 100.0,
            };
            let target = (current_scale * IMAGE_ZOOM_STEP.powf(notches))
                .clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE);
            if (target - current_scale).abs() < 0.0001 {
                return;
            }
            let cursor = (
                f32::from(event.position.x) - (metrics.left + metrics.width * 0.5),
                f32::from(event.position.y) - (metrics.top + metrics.height * 0.5),
            );
            let new_content = (
                metrics.natural_width * target,
                metrics.natural_height * target,
            );
            let (pan_x, pan_y) = image_clamp_pan(
                image_anchor_zoom(cursor, base_pan, current_scale, target),
                new_content,
                viewport,
            );
            if let Some(file) = self.active_file_mut() {
                file.image_zoom = Some(target);
                file.image_pan = Point {
                    x: px(pan_x),
                    y: px(pan_y),
                };
            }
        } else {
            if delta_x == 0.0 && delta_y == 0.0 {
                return;
            }
            if content.0 <= viewport.0 && content.1 <= viewport.1 {
                return;
            }
            let (pan_x, pan_y) = image_clamp_pan(
                (base_pan.0 + delta_x, base_pan.1 + delta_y),
                content,
                viewport,
            );
            if let Some(file) = self.active_file_mut() {
                file.image_pan = Point {
                    x: px(pan_x),
                    y: px(pan_y),
                };
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn image_on_drag(
        &mut self,
        position: Point<Pixels>,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) {
        let Some((origin, start_pan)) = self.image_drag_origin else {
            return;
        };
        let metrics = metrics.get();
        if metrics.natural_width <= 0.0
            || metrics.natural_height <= 0.0
            || metrics.width <= 0.0
            || metrics.height <= 0.0
        {
            return;
        }
        let dx = f32::from(position.x) - f32::from(origin.x);
        let dy = f32::from(position.y) - f32::from(origin.y);
        let content = (
            metrics.natural_width * metrics.scale,
            metrics.natural_height * metrics.scale,
        );
        let (pan_x, pan_y) = image_clamp_pan(
            (f32::from(start_pan.x) + dx, f32::from(start_pan.y) + dy),
            content,
            (metrics.width, metrics.height),
        );
        if let Some(file) = self.active_file_mut() {
            file.image_pan = Point {
                x: px(pan_x),
                y: px(pan_y),
            };
        }
        cx.notify();
    }

    /// Multiply the current absolute scale by `factor`, keeping the centre of
    /// the viewer fixed. Until the bitmap has been decoded there is no scale to
    /// multiply, so the click is ignored.
    pub(super) fn image_zoom_by(
        &mut self,
        factor: f32,
        metrics: &Rc<Cell<ImageViewerMetrics>>,
        cx: &mut Context<Self>,
    ) {
        let metrics = metrics.get();
        if !metrics.loaded
            || metrics.scale <= 0.0
            || metrics.natural_width <= 0.0
            || metrics.width <= 0.0
            || metrics.height <= 0.0
        {
            return;
        }
        // Rapid clicks can land between frames; the file holds the newest
        // scale, the painted metrics only the last frame's.
        let (current, stored_pan) = match self.active_file() {
            Some(file) => (
                file.image_zoom.unwrap_or(metrics.scale),
                (f32::from(file.image_pan.x), f32::from(file.image_pan.y)),
            ),
            None => (metrics.scale, (metrics.pan_x, metrics.pan_y)),
        };
        let target = (current * factor).clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE);
        if (target - current).abs() < 0.0001 {
            return;
        }
        let viewport = (metrics.width, metrics.height);
        let visible_content = (
            metrics.natural_width * current,
            metrics.natural_height * current,
        );
        let base_pan = image_clamp_pan(stored_pan, visible_content, viewport);
        let content = (
            metrics.natural_width * target,
            metrics.natural_height * target,
        );
        let (pan_x, pan_y) = image_clamp_pan(
            image_anchor_zoom((0.0, 0.0), base_pan, current, target),
            content,
            viewport,
        );
        if let Some(file) = self.active_file_mut() {
            file.image_zoom = Some(target);
            file.image_pan = Point {
                x: px(pan_x),
                y: px(pan_y),
            };
        }
        cx.notify();
    }

    /// `None` returns to fit-to-window, `Some(scale)` pins an absolute scale.
    pub(super) fn image_set_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
        if let Some(file) = self.active_file_mut() {
            file.image_zoom = zoom.map(|zoom| zoom.clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE));
            file.image_pan = Point::default();
            cx.notify();
        }
    }
    pub(super) fn next_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}{}", self.next_id)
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
            (borrowed.diff.path.clone(), borrowed.diff.staged)
        });
        let Some((path, staged)) = identity else {
            // Generated views (commit/stash) are handled by their callers.
            return false;
        };
        let current = ticket.is_some_and(|ticket| ticket == self.editor_open_seq);
        let existing = self.editors.iter().position(|editor| {
            editor.diff.as_ref().is_some_and(|view| {
                let borrowed = view.borrow();
                borrowed.diff.path == path && borrowed.diff.staged == staged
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
                self.refresh_quick_diff();
                active
            }
            None if current => {
                self.set_active_file(file, false, cx);
                true
            }
            None => false,
        }
    }

    pub(super) fn set_active_file(
        &mut self,
        file: OpenFile,
        preview: bool,
        cx: &mut Context<Self>,
    ) {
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
        // so drop the cached line index instead of trusting the key alone.
        *self.editor_lines_cache.borrow_mut() = None;
        // Diff tabs scroll their own container; plain tabs use the virtualized
        // line list.
        if self.editors[self.active_editor].diff.is_some() {
            self.diff_scroll.scroll_to_item(0, ScrollStrategy::Top);
        } else {
            self.editor_lines_scroll
                .scroll_to_item(0, ScrollStrategy::Top);
        }
        self.refresh_quick_diff();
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
        self.reveal_editor_tab(index);
        cx.notify();
    }

    /// Workspace-relative and absolute paths for an editor tab, when it has a
    /// file behind it. Diff tabs resolve their underlying file; generated
    /// commit views do not.
    pub(super) fn editor_tab_paths(&self, path: &str) -> Option<(String, String)> {
        let file = self.editors.iter().find(|file| file.path == path)?;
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
                .active_root()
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
        let max_x = f32::from(handle.max_offset().width);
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
                let mut reloaded = OpenFile::from_service(content, remote);
                reloaded.version = self.editors[index].version.wrapping_add(1);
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
    use super::*;

    #[test]
    fn editor_line_index_matches_split_semantics() {
        let text = "one\ntwo\n\nfour";
        let index = EditorLineIndex::new(text, 100);
        let lines: Vec<&str> = index
            .ranges
            .iter()
            .map(|range| &text[range.clone()])
            .collect();
        assert_eq!(lines, vec!["one", "two", "", "four"]);
        assert_eq!(index.max_columns, 4);

        let trailing = "one\n";
        let index = EditorLineIndex::new(trailing, 100);
        assert_eq!(index.len(), 2);
        assert_eq!(&trailing[index.ranges[1].clone()], "");

        let capped = "a\nb\nc\n";
        let index = EditorLineIndex::new(capped, 2);
        assert_eq!(index.len(), 2);
        assert_eq!(&capped[index.ranges[1].clone()], "b");
    }

    #[test]
    fn the_diff_right_column_matches_a_plain_split() {
        // The diff's working-tree column used to split the whole file per
        // painted slice. It now slices a cached index, which must address the
        // same lines `str::split` produced: one trailing newline is not a line.
        for text in ["", "a", "a\n", "a\nb", "a\nb\n", "a\n\n", "\n", "a\nb\nc\n"] {
            let index = EditorLineIndex::new(text, 100);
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

    #[test]
    fn editor_line_index_rejects_a_shorter_reloaded_buffer() {
        // Replace All can rewrite an open file while its cached index still
        // describes the previous text; the last cached range must not be
        // trusted once the buffer shrinks (it used to panic while slicing).
        let index = EditorLineIndex::new("# Smoke\n\noriginal\nchanged line\n", 100);
        assert!(index.fits("# Smoke\n\noriginal\nchanged line\n"));
        assert!(!index.fits("# Smoke\n\nrevised\nchanged line\n"));
        assert!(!index.fits(&format!(
            "# Smoke\n\noriginal\nchanged line\n{}",
            "x".repeat(10)
        )));
    }

    fn open_file(text: &str) -> OpenFile {
        OpenFile::from_content(FileContent {
            path: "a.txt".to_string(),
            abs_path: PathBuf::from("a.txt"),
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
    fn editor_line_index_rejects_a_same_length_buffer_with_a_split_character() {
        // "α\nb" is 4 bytes with a line ending at byte 2; "aé\n" is also 4
        // bytes but byte 2 falls inside 'é'. Reusing the cached ranges would
        // slice at a non-boundary and panic.
        let index = EditorLineIndex::new("α\nb", 100);
        assert!(index.fits("α\nb"));
        assert!(!index.fits("aé\n"));
    }

    #[test]
    fn editor_line_index_reports_lines_hidden_by_the_cap() {
        let text = "a\nb\nc\nd\n";
        let index = EditorLineIndex::new(text, 3);
        assert_eq!(index.len(), 3);
        assert_eq!(index.hidden_lines, 2);
        let full = EditorLineIndex::new(text, 100);
        assert_eq!(full.hidden_lines, 0);
        assert_eq!(full.len(), 5);
        // The scroll extent never follows a pathological line past the cut.
        let long = format!("{}\n", "x".repeat(EDITOR_MAX_LINE_COLUMNS + 10));
        let index = EditorLineIndex::new(&long, 10);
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
    fn diff_flat_rows_expand_gaps_and_track_hunk_starts() {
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

        let collapsed = diff_list_rows(&diff, &HashSet::new());
        let expanded = diff_list_rows(&diff, &HashSet::from([0]));
        let gap_count = collapsed
            .iter()
            .find_map(|row| match row {
                DiffListRow::GapToggle { count, .. } => Some(*count),
                _ => None,
            })
            .expect("two hunks should leave one gap");
        assert!(gap_count > 0);
        assert_eq!(expanded.len() - collapsed.len(), gap_count);
        assert!(
            collapsed
                .iter()
                .any(|row| matches!(row, DiffListRow::GapToggle { .. }))
        );

        for (hunk, entry) in diff.hunks.iter().enumerate() {
            let index = diff_hunk_flat_index(&diff, &HashSet::new(), hunk);
            match collapsed[index] {
                DiffListRow::Line { row_index, .. } => assert_eq!(row_index, entry.first_row()),
                _ => panic!("hunk {hunk} should start on a line row"),
            }
        }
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
}
