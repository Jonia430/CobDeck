//! Git review using KIT for patch rendering and selection, host-verified
//! hunk commands, and the regular file editor for the writable working copy.

mod model;
mod review;
mod split;

use std::{cell::Cell, ops::Range, rc::Rc};

use cob_fs::{FsError, LocalFs};
use cob_git::{CommitDetail, FileDiff};
use gpui_kit::base::AutoScroll;
use gpui_kit::component::diff::{
    Diff, DiffFile, DiffFileStatus, DiffLinePosition, DiffMode, DiffSide, DiffSpanHighlight,
    DiffState,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle},
    h_flex,
    input::{Input, InputEvent, InputState},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, Bounds, Context, ElementId, Entity, EventEmitter,
    Focusable as _, InputEvent as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Render, ScrollDelta, ScrollEvent, SharedString, Subscription,
    Window, canvas, div, px,
};

use crate::backend::Backend;
use crate::i18n::{tr, tr_args};
use crate::pane_dock::{PaneDragSource, PaneHeaderControls};
use crate::prefs::{self, DiffViewMode, Prefs};
use crate::runtime;
use crate::server_backend::ServerFs;
use crate::server_git::commit_detail_from_protocol;

const REMOTE_DIFF_LIMIT: usize = 2 * 1024 * 1024;
const SELECTION_SCROLL_EDGE: Pixels = px(16.0);
const SELECTION_SCROLL_RAMP: Pixels = px(80.0);
const SELECTION_SCROLL_MIN_STEP: Pixels = px(12.0);
const SELECTION_SCROLL_MAX_STEP: Pixels = px(64.0);

#[derive(Clone, Copy)]
struct DiffSelectionDrag {
    position: Point<Pixels>,
    bounds: Bounds<Pixels>,
    window: AnyWindowHandle,
}

fn kit_diff_mode(mode: DiffViewMode) -> DiffMode {
    match mode {
        DiffViewMode::Unified => DiffMode::Unified,
        DiffViewMode::Split => DiffMode::Split,
    }
}

fn file_display_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn comparison_title(left: &str, right: &str) -> SharedString {
    format!("{} ↔ {}", file_display_name(left), file_display_name(right)).into()
}

/// Element id of the clickable file path in a unified diff header.
fn diff_file_path_id(path: &str) -> ElementId {
    (ElementId::from("diff-file-path"), path.to_string()).into()
}

fn diff_status_label(status: DiffFileStatus) -> Option<String> {
    match status {
        DiffFileStatus::Added => Some(tr("新增文件")),
        DiffFileStatus::Deleted => Some(tr("已删除文件")),
        DiffFileStatus::Renamed => Some(tr("已重命名")),
        DiffFileStatus::Copied => Some(tr("已复制")),
        DiffFileStatus::Conflicted => Some(tr("有冲突")),
        _ => None,
    }
}

/// The kit diff file header keeps its layout and information, with the path
/// as a click target that copies it and confirms with a toast.
fn diff_file_header(document: &DiffFile, _window: &mut Window, cx: &mut App) -> AnyElement {
    let name: SharedString = match (document.original_path(), document.modified_path()) {
        (Some(old), Some(new)) if old != new => format!("{old} → {new}").into(),
        _ => document.path().clone(),
    };
    let muted = cx.theme().muted_foreground;
    let path = crate::ui::copy_path::copy_path_control(
        diff_file_path_id(document.path()),
        document.path().clone(),
        Label::new(name)
            .font_medium()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis(),
        cx,
    );
    let statistics = (!matches!(
        document.status(),
        DiffFileStatus::Unchanged | DiffFileStatus::Conflicted
    ) && document.source_lines().next().is_some())
    .then(|| format!("+{} −{}", document.additions(), document.deletions()));
    let status = diff_status_label(document.status());
    h_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .child(h_flex().min_w_0().flex_1().gap_2().child(path))
        .children(statistics.map(|text| div().text_xs().text_color(muted).child(text)))
        .children(status.map(|text| div().text_xs().text_color(muted).child(text)))
        .into_any_element()
}

fn preference_diff_mode(mode: DiffMode) -> DiffViewMode {
    match mode {
        DiffMode::Split => DiffViewMode::Split,
        _ => DiffViewMode::Unified,
    }
}

gpui_kit::actions!(diff_find, [OpenFind, NextChange, PreviousChange]);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffPaneEvent {
    OpenFile(String),
    EditorAttached,
    Pin,
    Hunk(cob_server_protocol::GitAction),
    CommitAction { operation: String, hash: String },
}

impl EventEmitter<DiffPaneEvent> for DiffPane {}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DiffMatch {
    position: DiffLinePosition,
    /// Context lines are present on both sides of a split diff, but still form
    /// one navigable match.
    counterpart: Option<DiffLinePosition>,
    span: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CommitHeader {
    hash: String,
    author: String,
    date: String,
    message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DiffDocument {
    Empty,
    Patch(String),
    Review {
        patch: String,
        revision: Option<String>,
        source: Option<std::sync::Arc<model::Source>>,
    },
    Binary,
    Truncated,
    Commit {
        header: CommitHeader,
        patch: String,
    },
}

impl DiffDocument {
    fn patch_text(&self) -> Option<&str> {
        match self {
            Self::Patch(patch) | Self::Review { patch, .. } | Self::Commit { patch, .. } => {
                Some(patch)
            }
            _ => None,
        }
    }

    fn commit_header(&self) -> Option<&CommitHeader> {
        match self {
            Self::Commit { header, .. } => Some(header),
            _ => None,
        }
    }
}

fn diff_document(diff: Option<FileDiff>) -> DiffDocument {
    let Some(diff) = diff else {
        return DiffDocument::Empty;
    };
    if diff.binary {
        return DiffDocument::Binary;
    }
    if diff.truncated {
        return DiffDocument::Truncated;
    }
    cob_git::full_context_patch(&diff)
        .map(DiffDocument::Patch)
        .unwrap_or(DiffDocument::Empty)
}

fn commit_document(detail: CommitDetail) -> DiffDocument {
    DiffDocument::Commit {
        header: CommitHeader {
            hash: detail.hash,
            author: detail.author,
            date: detail.date,
            message: detail.message,
        },
        patch: detail.patch,
    }
}

fn patch_is_binary(patch: &str) -> bool {
    patch
        .lines()
        .any(|line| line.starts_with("Binary files ") || line == "GIT binary patch")
}

fn remote_patch_document(bytes: &[u8], truncated: bool) -> DiffDocument {
    if truncated || bytes.len() >= REMOTE_DIFF_LIMIT {
        return DiffDocument::Truncated;
    }
    if bytes.is_empty() {
        return DiffDocument::Empty;
    }
    let patch = String::from_utf8_lossy(bytes).into_owned();
    if patch_is_binary(&patch) {
        DiffDocument::Binary
    } else {
        DiffDocument::Patch(patch)
    }
}

pub struct DiffPane {
    review: review::Review,
    stash: bool,
    backend: Backend,
    path: String,
    orig_path: Option<String>,
    /// Whether the tab shows HEAD → index (staged) or index → working tree.
    staged: bool,
    /// `Some(left)` marks a two-file comparison; `path` is the right side.
    comparison_left: Option<String>,
    /// `Some(revision)` marks a commit view loaded with `git show`.
    commit: Option<String>,
    /// Metadata for the shown commit; `None` for file and comparison diffs.
    commit_header: Option<CommitHeader>,
    title: SharedString,
    state: Option<Entity<DiffState>>,
    /// The file has no textual change (the shown side is unchanged, or the
    /// change is only a mode bit).
    empty: bool,
    error: Option<SharedString>,
    /// Guards an older asynchronous read from replacing a newer load.
    load_generation: u64,
    /// `focus` ran before the viewer existed; focus it once it is built.
    focus_on_load: bool,
    /// The exact patch is retained so find can locate lines without relying on
    /// KIT's private document internals.
    patch_text: String,
    mode: DiffMode,
    find: Entity<InputState>,
    find_open: bool,
    find_matches: Vec<DiffMatch>,
    find_index: usize,
    /// The code viewport, recorded by a transparent canvas used only for
    /// pointer tracking. Toolbar and find-bar bounds must not start scrolling.
    diff_viewport: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// A left-button drag that began inside the code viewport.
    selection_drag: Option<DiffSelectionDrag>,
    /// KIT's selection mask consumes the synthetic wheel in its capture phase,
    /// so the app pairs each wheel step with a held-pointer move.
    selection_auto_scroll: AutoScroll,
    /// Drag handle supplied by the hosting Dock panel; `None` outside the Dock.
    pane_drag: Option<PaneDragSource>,
    /// Maximize/restore and close handles supplied by the hosting Dock panel.
    pane_controls: Option<PaneHeaderControls>,
    /// Whether the hosting pane is currently zoomed.
    pane_zoomed: bool,
    _find_sub: Subscription,
}

impl DiffPane {
    #[cfg(test)]
    pub(crate) fn patch_contains(&self, text: &str) -> bool {
        self.patch_text.contains(text)
    }
    pub fn new(
        backend: Backend,
        path: String,
        orig_path: Option<String>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::create(backend, path, orig_path, staged, None, None, window, cx)
    }

    /// Open a read-only comparison between two files. `left_path` is the
    /// left side and `right_path` is the right side.
    pub fn new_comparison(
        backend: Backend,
        left_path: String,
        right_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::create(
            backend,
            right_path,
            None,
            false,
            Some(left_path),
            None,
            window,
            cx,
        )
    }

    /// Open a read-only view of one commit: metadata and its unified patch.
    pub fn new_commit(
        backend: Backend,
        revision: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::create(
            backend,
            String::new(),
            None,
            false,
            None,
            Some(revision),
            window,
            cx,
        )
    }

    fn create(
        backend: Backend,
        path: String,
        orig_path: Option<String>,
        staged: bool,
        comparison_left: Option<String>,
        commit: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = match (&commit, comparison_left.as_deref()) {
            (Some(revision), _) if revision.starts_with("stash:") => tr("储藏差异").into(),
            (Some(revision), _) => tr_args("提交 {hash}", &[("hash", revision.clone())]).into(),
            (None, Some(left)) => comparison_title(left, &path),
            (None, None) => file_display_name(&path).into(),
        };
        let find = cx.new(|cx| InputState::new(window, cx).placeholder(tr("在 diff 中查找…")));
        let find_sub = cx.subscribe_in(
            &find,
            window,
            |this, _input, event: &InputEvent, _window, cx| match event {
                InputEvent::Change => this.refresh_find(cx),
                InputEvent::PressEnter { shift, .. } => this.move_find(*shift, cx),
                InputEvent::Focus | InputEvent::Blur => {}
            },
        );
        let mut this = Self {
            review: review::Review::default(),
            stash: commit
                .as_deref()
                .is_some_and(|hash| hash.starts_with("stash:")),
            backend,
            path,
            orig_path,
            staged,
            comparison_left,
            commit,
            commit_header: None,
            title,
            state: None,
            empty: false,
            error: None,
            load_generation: 0,
            focus_on_load: false,
            patch_text: String::new(),
            mode: kit_diff_mode(cx.global::<Prefs>().diff_mode),
            find,
            find_open: false,
            find_matches: Vec::new(),
            find_index: 0,
            diff_viewport: Rc::new(Cell::new(None)),
            selection_drag: None,
            selection_auto_scroll: AutoScroll::default(),
            pane_drag: None,
            pane_controls: None,
            pane_zoomed: false,
            _find_sub: find_sub,
        };
        this.load(cx);
        this
    }

    pub(crate) fn set_pane_drag(&mut self, drag: Option<PaneDragSource>, cx: &mut Context<Self>) {
        self.pane_drag = drag;
        cx.notify();
    }

    pub(crate) fn set_pane_controls(
        &mut self,
        controls: Option<PaneHeaderControls>,
        cx: &mut Context<Self>,
    ) {
        self.pane_controls = controls;
        cx.notify();
    }

    pub(crate) fn set_pane_zoomed(&mut self, zoomed: bool, cx: &mut Context<Self>) {
        if self.pane_zoomed == zoomed {
            return;
        }
        self.pane_zoomed = zoomed;
        cx.notify();
    }

    pub fn title(&self) -> SharedString {
        self.title.clone()
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn staged(&self) -> bool {
        self.staged
    }

    pub fn orig_path(&self) -> Option<&str> {
        self.orig_path.as_deref()
    }

    pub fn is_comparison(&self) -> bool {
        self.comparison_left.is_some()
    }

    pub fn commit_hash(&self) -> Option<&str> {
        self.commit.as_deref()
    }

    pub fn is_commit(&self) -> bool {
        self.commit.is_some()
    }

    /// Left and right paths for a two-file comparison, in that order.
    pub fn comparison(&self) -> Option<(&str, &str)> {
        self.comparison_left
            .as_deref()
            .map(|left| (left, self.path.as_str()))
    }

    fn set_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        if self.editor().is_some_and(|e| e.read(cx).is_dirty()) {
            return;
        }
        self.mode = mode;
        if let Some(state) = &self.state {
            state.update(cx, |state, cx| state.set_mode(mode, cx));
        }
        self.focus_on_load = true;
        cx.notify();
    }

    pub(crate) fn sync_preference_mode(&mut self, mode: DiffViewMode, cx: &mut Context<Self>) {
        self.set_mode(kit_diff_mode(mode), cx);
    }

    fn move_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.mode == DiffMode::Split
            && let Some(split) = &mut self.review.split
        {
            split.move_change(forward, cx);
            return;
        }
        let Some(state) = &self.state else {
            return;
        };
        state.update(cx, |state, cx| {
            if forward {
                state.next_change(cx);
            } else {
                state.previous_change(cx);
            }
        });
    }

    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = true;
        let handle = self.find.read(cx).focus_handle(cx);
        handle.focus(window, cx);
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = false;
        self.find_matches.clear();
        self.find_index = 0;
        if let Some(split) = &self.review.split {
            split.highlight(&[], 0, cx);
        }
        self.find
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.focus(window, cx);
        cx.notify();
    }

    fn toggle_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_open {
            self.close_find(window, cx);
        } else {
            self.open_find(window, cx);
        }
    }

    fn refresh_find(&mut self, cx: &mut Context<Self>) {
        self.refresh_find_results(true, cx);
    }

    fn refresh_find_results(&mut self, reveal: bool, cx: &mut Context<Self>) {
        let query = self.find.read(cx).value().to_string();
        self.find_matches.clear();
        if !query.is_empty()
            && let Some(state) = &self.state
        {
            let state = state.read(cx);
            self.find_matches = if self.mode == DiffMode::Split
                && let Some(split) = &self.review.split
                && let [file] = state.files()
            {
                split.find_matches(file.path(), &query)
            } else {
                diff_find_matches(&self.patch_text, state.files(), &query)
            };
        }
        if reveal {
            self.find_index = 0;
            self.reveal_active_match(cx);
        } else {
            // Repaint matches after an edit without stealing the user's caret.
            self.find_index = self
                .find_index
                .min(self.find_matches.len().saturating_sub(1));
            if let Some(split) = &self.review.split {
                split.highlight(&self.find_matches, self.find_index, cx);
            }
        }
        cx.notify();
    }

    fn move_find(&mut self, backward: bool, cx: &mut Context<Self>) {
        let count = self.find_matches.len();
        let Some(next) = next_match_index(self.find_index, count, backward) else {
            return;
        };
        self.find_index = next;
        self.reveal_active_match(cx);
        cx.notify();
    }

    fn reveal_active_match(&mut self, cx: &mut Context<Self>) {
        if self.mode == DiffMode::Split
            && let Some(split) = &self.review.split
        {
            split.highlight(&self.find_matches, self.find_index, cx);
        }
        let Some(position) = self
            .find_matches
            .get(self.find_index)
            .map(|matched| matched.position.clone())
        else {
            return;
        };
        if self.mode == DiffMode::Split
            && let Some(split) = &mut self.review.split
        {
            split.reveal_match(&position, &self.find_matches[self.find_index].span, cx);
        } else if let Some(state) = &self.state {
            state.update(cx, |state, cx| state.scroll_to_line(position, cx));
        }
    }

    /// Give the kit viewer keyboard focus so its native scroll, selection and
    /// copy keys work as soon as the diff tab becomes active. Returns false
    /// while there is no viewer (loading or an error) so the shell can keep
    /// the window's root focus instead.
    pub(crate) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.mode == DiffMode::Split
            && let Some(split) = &self.review.split
        {
            split.focus(window, cx);
            self.focus_on_load = false;
            return true;
        }
        if self.mode == DiffMode::Split && self.review.pending.is_some() {
            self.focus_on_load = true;
            return false;
        }
        let Some(state) = &self.state else {
            // The patch is still loading; take focus when the viewer appears.
            self.focus_on_load = true;
            return false;
        };
        self.focus_on_load = false;
        let handle = state.read(cx).focus_handle(cx);
        handle.focus(window, cx);
        true
    }

    /// Reload the patch. Both backends read off the UI thread: a local
    /// `git diff` is several process spawns, which is slow on a VM. The current
    /// viewer stays on screen until the new patch lands, and an unchanged
    /// patch keeps it (scroll, selection, highlighting) untouched.
    pub(crate) fn load(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.review.reload_when_clean = self.editor().is_some_and(|e| e.read(cx).is_dirty());
        if self.review.reload_when_clean {
            return;
        }
        let generation = self.load_generation;
        let path = self.path.clone();
        let orig_path = self.orig_path.clone();
        let staged = self.staged;
        let comparison_left = self.comparison_left.clone();
        let commit = self.commit.clone();
        let stash = self.stash;
        let (tx, rx) = async_channel::bounded(1);
        let backend = self.backend.clone();
        runtime::runtime().spawn(async move {
            let mut content = None;
            let result = if let Some(revision) = commit {
                if stash {
                    backend
                        .git_stash_show(revision.trim_start_matches("stash:").into())
                        .resolve()
                        .await
                        .map(|result| {
                            if result.truncated {
                                DiffDocument::Truncated
                            } else {
                                commit_document(commit_detail_from_protocol(result))
                            }
                        })
                        .map_err(|error| error.to_string())
                } else {
                    load_git_commit(&backend, &revision).await
                }
            } else if let Some(left) = comparison_left {
                match backend {
                    Backend::Local(fs) => tokio::task::spawn_blocking(move || {
                        load_local_comparison(&fs, &left, &path)
                    })
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()))
                    .map(diff_document),
                    Backend::Server(fs) => load_server_comparison(&fs, &left, &path)
                        .await
                        .map(diff_document),
                }
            } else {
                let document = load_git_diff(&backend, &path, orig_path.as_deref(), staged).await;
                if let Ok(doc) = &document {
                    content = working_copy(&backend, &path, staged, doc).await;
                }
                document
            };
            let _ = tx.send((result, content)).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok((result, content)) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.load_generation == generation {
                    this.finish_load(result, content, cx);
                }
            });
        })
        .detach();
    }

    fn finish_load(
        &mut self,
        result: Result<DiffDocument, String>,
        content: Option<cob_fs::FileContent>,
        cx: &mut Context<Self>,
    ) {
        if self.editor().is_some_and(|e| e.read(cx).is_dirty()) {
            self.review.reload_when_clean = true;
            return;
        }
        let same = self
            .review
            .update_document(result.as_ref().ok(), content, cx);
        if self.state.is_some()
            && same
            && let Ok(document) = &result
            && let Some(patch) = document.patch_text()
            && patch == self.patch_text
            && document.commit_header() == self.commit_header.as_ref()
        {
            return;
        }
        self.stop_selection_auto_scroll();
        self.error = None;
        self.empty = false;
        self.state = None;
        self.patch_text.clear();
        self.commit_header = None;
        self.find_matches.clear();
        self.find_index = 0;
        match result {
            Ok(document) => self.apply_diff(document, cx),
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
            }
        }
    }

    fn begin_selection_drag(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bounds) = self.diff_viewport.get() else {
            return;
        };
        // Leave the bottom and right scrollbar lanes to their own gestures.
        const SCROLLBAR_GUARD: Pixels = px(12.0);
        if !bounds.contains(&position)
            || position.y >= bounds.bottom() - SCROLLBAR_GUARD
            || position.x >= bounds.right() - SCROLLBAR_GUARD
        {
            return;
        }
        self.selection_auto_scroll.stop();
        self.selection_drag = Some(DiffSelectionDrag {
            position,
            bounds,
            window: window.window_handle(),
        });
        cx.notify();
    }

    fn update_selection_drag(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bounds) = self.diff_viewport.get() else {
            self.stop_selection_auto_scroll();
            return;
        };
        let Some(drag) = self.selection_drag.as_mut() else {
            return;
        };
        drag.position = position;
        drag.bounds = bounds;
        drag.window = window.window_handle();

        let delta = horizontal_selection_autoscroll_delta(position.x, bounds);
        self.selection_auto_scroll
            .set(delta, cx, |delta, this, cx| {
                let Some(drag) = this.selection_drag else {
                    this.selection_auto_scroll.stop();
                    return;
                };
                const HIT_TEST_INSET: Pixels = px(1.0);
                let position = Point {
                    x: drag.position.x.clamp(
                        drag.bounds.left() + HIT_TEST_INSET,
                        drag.bounds.right() - HIT_TEST_INSET,
                    ),
                    y: drag.position.y.clamp(
                        drag.bounds.top() + HIT_TEST_INSET,
                        drag.bounds.bottom() - HIT_TEST_INSET,
                    ),
                };
                let window = drag.window;
                cx.defer(move |cx| {
                    _ = window.update(cx, |_, window, cx| {
                        // Move the held cursor over the previous frame's visible
                        // text before scrolling; the mask stops the wheel before
                        // its bubble listeners, so the wheel alone cannot extend
                        // the selection.
                        window.dispatch_event(
                            MouseMoveEvent {
                                position,
                                pressed_button: Some(MouseButton::Left),
                                ..Default::default()
                            }
                            .to_platform_input(),
                            cx,
                        );
                        window.dispatch_event(
                            ScrollEvent {
                                position,
                                delta: ScrollDelta::Pixels(Point {
                                    x: -delta,
                                    y: px(0.0),
                                }),
                                ..Default::default()
                            }
                            .to_platform_input(),
                            cx,
                        );
                    });
                });
            });
        cx.notify();
    }

    fn stop_selection_auto_scroll(&mut self) {
        self.selection_auto_scroll.stop();
        self.selection_drag = None;
    }

    fn apply_diff(&mut self, document: DiffDocument, cx: &mut Context<Self>) {
        self.commit_header = document.commit_header().cloned();
        let patch = match document {
            DiffDocument::Empty => {
                self.empty = true;
                cx.notify();
                return;
            }
            DiffDocument::Binary => {
                self.error = Some(tr("二进制文件，无法显示文本 diff").into());
                cx.notify();
                return;
            }
            DiffDocument::Truncated => {
                self.error = Some(if self.is_commit() {
                    tr("提交内容过大，已跳过 diff 显示").into()
                } else {
                    tr("文件过大，已跳过 diff 显示").into()
                });
                cx.notify();
                return;
            }
            DiffDocument::Commit { patch, .. } if patch.trim().is_empty() => {
                self.empty = true;
                cx.notify();
                return;
            }
            DiffDocument::Review { patch, .. }
            | DiffDocument::Patch(patch)
            | DiffDocument::Commit { patch, .. } => patch,
        };
        let language = if self.is_commit() {
            String::new()
        } else {
            self.path
                .rsplit_once('.')
                .map(|(_, extension)| extension.to_string())
                .unwrap_or_default()
        };
        let files = match DiffFile::parse(&patch) {
            Ok(files) => files,
            Err(error) => {
                self.error =
                    Some(tr_args("无法解析 diff：{error}", &[("error", error.to_string())]).into());
                cx.notify();
                return;
            }
        };
        let files: Vec<DiffFile> = if self.is_commit() {
            files
        } else {
            files
                .into_iter()
                .map(|file| file.with_language(language.clone()))
                .collect()
        };
        self.review.index_patch(&patch, &files);
        self.patch_text = patch;
        self.state = Some(cx.new(|cx| {
            DiffState::new(files, cx)
                .with_mode(self.mode)
                .with_context_lines((!self.review.expanded).then_some(3))
        }));
        if self.mode != DiffMode::Split || self.review.pending.is_none() {
            self.refresh_find(cx);
        }
        cx.notify();
    }

    fn mode_toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::assets::IconName;
        let (mode, icon, tooltip) = if self.mode == DiffMode::Split {
            (DiffMode::Unified, IconName::Rows2, tr("切换到统一视图"))
        } else {
            (DiffMode::Split, IconName::Columns2, tr("切换到分栏视图"))
        };
        let dirty = self.editor().is_some_and(|e| e.read(cx).is_dirty());
        let find_open = self.find_open;
        let drag_area = crate::pane_dock::attach_pane_drag(
            div()
                .id(("v1-diff-drag", cx.entity().entity_id()))
                .flex_1()
                .h_full()
                .min_w_4()
                .flex()
                .items_center()
                .pl_1()
                .child(
                    Icon::new(gpui_kit::assets::IconName::GripVertical)
                        .xsmall()
                        .text_color(cx.theme().muted_foreground),
                ),
            self.pane_drag.clone(),
            self.title.clone(),
        );
        h_flex()
            .id("v1-diff-toolbar")
            .h(px(34.0))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.review_tools(cx))
            .child(drag_area)
            .child(
                Button::new("v1-diff-mode")
                    .ghost()
                    .xsmall()
                    .icon(icon)
                    .disabled(dirty)
                    .tooltip(if dirty {
                        tr("文件有未保存的编辑，请先保存")
                    } else {
                        tooltip
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_mode(mode, cx);
                        if this.mode != mode {
                            return;
                        }
                        prefs::update(cx, |prefs| {
                            prefs.diff_mode = preference_diff_mode(mode);
                        });
                    })),
            )
            .child(
                Button::new("v1-diff-previous-change")
                    .ghost()
                    .xsmall()
                    .icon(gpui_kit::assets::IconName::ChevronUp)
                    .tooltip(tr("上一个更改"))
                    .on_click(cx.listener(|this, _, _, cx| this.move_change(false, cx))),
            )
            .child(
                Button::new("v1-diff-next-change")
                    .ghost()
                    .xsmall()
                    .icon(gpui_kit::assets::IconName::ChevronDown)
                    .tooltip(tr("下一个更改"))
                    .on_click(cx.listener(|this, _, _, cx| this.move_change(true, cx))),
            )
            .child(
                Button::new("v1-diff-find-toggle")
                    .ghost()
                    .xsmall()
                    .selected(find_open)
                    .toggled(find_open)
                    .icon(gpui_kit::assets::IconName::Search)
                    .tooltip(tr("在 diff 中查找"))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_find(window, cx))),
            )
            .children((!self.is_commit() && !self.path.is_empty()).then(|| {
                Button::new("v1-diff-open-file")
                    .ghost()
                    .xsmall()
                    .icon(gpui_kit::assets::IconName::FileText)
                    .tooltip(tr("打开文件"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.is_commit() && !this.path.is_empty() {
                            cx.emit(DiffPaneEvent::OpenFile(this.path.clone()));
                        }
                    }))
            }))
            .children(
                self.pane_controls
                    .as_ref()
                    .map(|controls| controls.zoom_button("diff-pane-zoom", self.pane_zoomed, cx)),
            )
            .children(
                self.pane_controls
                    .as_ref()
                    .map(|controls| controls.close_button("diff-pane-close", cx)),
            )
            .into_any_element()
    }

    fn find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.find_matches.len();
        let status = if count == 0 {
            "0/0".to_string()
        } else {
            format!("{}/{}", self.find_index + 1, count)
        };
        h_flex()
            .id("v1-diff-find-bar")
            .h(px(36.0))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.find).small()),
            )
            .child(
                Label::new(status)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                Button::new("v1-diff-find-previous")
                    .ghost()
                    .xsmall()
                    .icon(gpui_kit::assets::IconName::ChevronUp)
                    .tooltip(tr("上一个匹配"))
                    .on_click(cx.listener(|this, _, _, cx| this.move_find(true, cx))),
            )
            .child(
                Button::new("v1-diff-find-next")
                    .ghost()
                    .xsmall()
                    .icon(gpui_kit::assets::IconName::ChevronDown)
                    .tooltip(tr("下一个匹配"))
                    .on_click(cx.listener(|this, _, _, cx| this.move_find(false, cx))),
            )
            .child(
                Button::new("v1-diff-find-close")
                    .ghost()
                    .xsmall()
                    .icon(gpui_kit::assets::IconName::Close)
                    .tooltip(tr("关闭查找"))
                    .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
            )
            .into_any_element()
    }

    fn find_highlights(&self, cx: &Context<Self>) -> Vec<DiffSpanHighlight> {
        let active_background = cx.theme().primary;
        let inactive_background = cx.theme().warning.opacity(0.35);
        self.find_matches
            .iter()
            .enumerate()
            .flat_map(|(ix, matched)| {
                [Some(&matched.position), matched.counterpart.as_ref()]
                    .into_iter()
                    .flatten()
                    .map(move |position| {
                        let highlight =
                            DiffSpanHighlight::new(position.clone(), matched.span.clone());
                        if ix == self.find_index {
                            highlight
                                .with_background(active_background)
                                .with_foreground(cx.theme().primary_foreground)
                        } else {
                            highlight.with_background(inactive_background)
                        }
                    })
            })
            .collect()
    }

    fn commit_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let header = self.commit_header.as_ref()?;
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let hash: String = header.hash.chars().take(7).collect();
        let mut lines = header.message.lines();
        let subject = lines.next().unwrap_or("").to_string();
        let body = lines.collect::<Vec<_>>().join("\n").trim().to_string();
        let full_hash = header.hash.clone();
        let mut banner = v_flex()
            .id("v1-commit-detail-header")
            .w_full()
            .flex_shrink_0()
            .px_3()
            .py_2()
            .gap_1()
            .border_b_1()
            .border_color(border)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        Label::new(subject)
                            .id("v1-commit-detail-subject")
                            .min_w_0()
                            .flex_1()
                            .text_sm()
                            .font_semibold()
                            .whitespace_normal(),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .rounded_md()
                            .bg(cx.theme().muted)
                            .pl_2()
                            .gap_1()
                            .child(
                                Label::new(hash)
                                    .id("v1-commit-detail-hash")
                                    .text_xs()
                                    .font_semibold(),
                            )
                            .child(
                                Button::new("commit-copy-hash")
                                    .ghost()
                                    .xsmall()
                                    .icon(gpui_kit::assets::IconName::Copy)
                                    .tooltip(tr("复制提交哈希"))
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(full_hash.clone()));
                                    }),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .text_xs()
                    .text_color(muted)
                    .child(
                        Label::new(header.author.clone())
                            .id("v1-commit-detail-author")
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    )
                    .child("·")
                    .child(
                        Label::new(header.date.clone())
                            .id("v1-commit-detail-date")
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis(),
                    ),
            );
        if !body.is_empty() {
            banner = banner.child(
                v_flex()
                    .id("v1-commit-detail-body")
                    .w_full()
                    .max_h(px(120.0))
                    .overflow_y_scroll()
                    .gap_0p5()
                    .children(body.lines().enumerate().map(|(ix, line)| {
                        Label::new(line.to_string())
                            .id(("v1-commit-detail-body-line", ix))
                            .w_full()
                            .text_xs()
                            .text_color(muted)
                            .whitespace_normal()
                    })),
            );
        }
        Some(banner.into_any_element())
    }
}

fn comparison_read_error(path: &str, error: impl std::fmt::Display) -> String {
    tr_args(
        "无法读取要对比的文件：{path}：{error}",
        &[("path", path.to_string()), ("error", error.to_string())],
    )
}

fn read_local_comparison_file(fs: &LocalFs, path: &str) -> Result<(Option<Vec<u8>>, bool), String> {
    match fs.read_bytes(path) {
        Ok(bytes) => Ok((Some(bytes), false)),
        Err(FsError::TooLarge(_)) => Ok((None, true)),
        Err(error) => Err(comparison_read_error(path, error)),
    }
}

/// Read both local files as raw bytes so the same FileDiff model and kit Diff
/// viewer used by Git changes handle encoding, binary detection and layout.
fn load_local_comparison(
    fs: &LocalFs,
    left_path: &str,
    right_path: &str,
) -> Result<Option<FileDiff>, String> {
    let (left, left_truncated) = read_local_comparison_file(fs, left_path)?;
    let (right, right_truncated) = read_local_comparison_file(fs, right_path)?;
    Ok(Some(FileDiff::compare(
        right_path,
        left_path,
        left.as_deref(),
        right.as_deref(),
        left_truncated || right_truncated,
    )))
}

/// Only the file API supplies the original encoding and the version
/// precondition for saving. A partial patch or a concurrent write leaves
/// the review readable without exposing a stale editable buffer.
async fn working_copy(
    fs: &Backend,
    path: &str,
    staged: bool,
    document: &DiffDocument,
) -> Option<cob_fs::FileContent> {
    let DiffDocument::Review {
        source: Some(source),
        ..
    } = document
    else {
        return None;
    };
    if staged || !source.exists[1] {
        return None;
    }
    fs.read_file(path).resolve().await.ok().filter(|file| {
        file.path == path
            && !file.etag.is_empty()
            && !file.binary
            && !file.truncated
            && !file.image
            && file.text == source.text[1]
    })
}

async fn load_git_diff(
    fs: &Backend,
    path: &str,
    orig_path: Option<&str>,
    staged: bool,
) -> Result<DiffDocument, String> {
    let diff = fs
        .git_diff(path, orig_path, staged)
        .resolve()
        .await
        .map_err(|error| error.to_string())?;
    if diff.truncated {
        return Ok(DiffDocument::Truncated);
    }
    if diff.binary {
        return Ok(DiffDocument::Binary);
    }
    if diff.text.is_empty() {
        return Ok(DiffDocument::Empty);
    }
    if let Some(context) = diff.context {
        let patch = context.patch.unwrap_or(diff.text);
        let source = model::Source::parse(&patch, [context.old_final_lf, context.new_final_lf])
            .map(std::sync::Arc::new);
        return Ok(DiffDocument::Review {
            patch,
            revision: diff.review_id,
            source,
        });
    }
    // Local patches already passed the native per-side byte and line limits.
    // Applying the wire cap again would hide valid large replacements.
    let document = if fs.is_remote() {
        remote_patch_document(diff.text.as_bytes(), false)
    } else {
        DiffDocument::Patch(diff.text)
    };
    Ok(match (document, diff.review_id) {
        (DiffDocument::Patch(patch), Some(revision)) => DiffDocument::Review {
            patch,
            revision: Some(revision),
            source: None,
        },
        (other, _) => other,
    })
}

async fn load_git_commit(fs: &Backend, revision: &str) -> Result<DiffDocument, String> {
    let result = fs
        .git_show(revision)
        .resolve()
        .await
        .map_err(|error| error.to_string())?;
    if result.truncated {
        return Ok(DiffDocument::Truncated);
    }
    Ok(commit_document(commit_detail_from_protocol(result)))
}

async fn read_server_comparison_file(
    fs: &ServerFs,
    path: &str,
) -> Result<(Option<Vec<u8>>, bool), String> {
    match fs.read_bytes(path).resolve().await {
        Ok(file) => Ok((Some(file.bytes), false)),
        Err(FsError::TooLarge(_)) => Ok((None, true)),
        Err(error) => Err(comparison_read_error(path, error)),
    }
}

async fn load_server_comparison(
    fs: &ServerFs,
    left_path: &str,
    right_path: &str,
) -> Result<Option<FileDiff>, String> {
    let (left, left_truncated) = read_server_comparison_file(fs, left_path).await?;
    let (right, right_truncated) = read_server_comparison_file(fs, right_path).await?;
    Ok(Some(FileDiff::compare(
        right_path,
        left_path,
        left.as_deref(),
        right.as_deref(),
        left_truncated || right_truncated,
    )))
}

fn diff_find_matches(patch: &str, files: &[DiffFile], query: &str) -> Vec<DiffMatch> {
    if query.is_empty() {
        return Vec::new();
    }

    let mut matches = Vec::new();
    let mut file_ix = 0;
    let mut has_file = false;
    let mut in_hunk = false;
    let mut old_line = 0;
    let mut new_line = 0;

    for raw in patch.lines() {
        if raw.starts_with("diff --git ") {
            if has_file {
                file_ix += 1;
            } else {
                has_file = true;
            }
            in_hunk = false;
            continue;
        }
        if let Some((old_start, new_start)) = parse_hunk_header(raw) {
            old_line = old_start;
            new_line = new_start;
            in_hunk = true;
            continue;
        }
        if !in_hunk || raw.starts_with('\\') {
            continue;
        }
        let Some(file) = files.get(file_ix) else {
            continue;
        };

        let (side, line, counterpart, text) = if let Some(text) = raw.strip_prefix('+') {
            let line = new_line;
            new_line += 1;
            (DiffSide::Modified, line, None, text)
        } else if let Some(text) = raw.strip_prefix('-') {
            let line = old_line;
            old_line += 1;
            (DiffSide::Original, line, None, text)
        } else if let Some(text) = raw.strip_prefix(' ') {
            let original_line = old_line;
            let modified_line = new_line;
            old_line += 1;
            new_line += 1;
            (
                DiffSide::Modified,
                modified_line,
                Some(DiffLinePosition::new(
                    file.path().clone(),
                    DiffSide::Original,
                    original_line,
                )),
                text,
            )
        } else {
            continue;
        };

        let position = DiffLinePosition::new(file.path().clone(), side, line);
        matches.extend(find_spans(text, query).into_iter().map(|span| DiffMatch {
            position: position.clone(),
            counterpart: counterpart.clone(),
            span,
        }));
    }
    matches
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let (old_spec, rest) = rest.split_once(" +")?;
    let (new_spec, _) = rest.split_once(' ')?;
    let old_start = old_spec.split(',').next()?.parse().ok()?;
    let new_start = new_spec.split(',').next()?.parse().ok()?;
    Some((old_start, new_start))
}

fn find_spans(text: &str, query: &str) -> Vec<Range<usize>> {
    let query_chars: Vec<char> = query.chars().collect();
    if query_chars.is_empty() {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    if chars.len() < query_chars.len() {
        return Vec::new();
    }

    let mut spans = Vec::new();
    for start in 0..=chars.len() - query_chars.len() {
        let matched = query_chars
            .iter()
            .zip(&chars[start..start + query_chars.len()])
            .all(|(expected, (_, actual))| {
                *expected == *actual
                    || (expected.is_ascii()
                        && actual.is_ascii()
                        && expected.eq_ignore_ascii_case(actual))
            });
        if !matched {
            continue;
        }
        let end = chars
            .get(start + query_chars.len())
            .map_or(text.len(), |(offset, _)| *offset);
        spans.push(chars[start].0..end);
    }
    spans
}

fn next_match_index(current: usize, count: usize, backward: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let current = current.min(count - 1);
    Some(if backward {
        (current + count - 1) % count
    } else {
        (current + 1) % count
    })
}

fn horizontal_selection_autoscroll_delta(
    pointer_x: Pixels,
    bounds: Bounds<Pixels>,
) -> Option<Pixels> {
    let left_trigger = bounds.left() + SELECTION_SCROLL_EDGE;
    let right_trigger = bounds.right() - SELECTION_SCROLL_EDGE;
    let ramp = SELECTION_SCROLL_EDGE + SELECTION_SCROLL_RAMP;
    if pointer_x > right_trigger {
        let intensity = ((pointer_x - right_trigger) / ramp).min(1.0);
        Some(
            SELECTION_SCROLL_MIN_STEP
                + intensity * (SELECTION_SCROLL_MAX_STEP - SELECTION_SCROLL_MIN_STEP),
        )
    } else if pointer_x < left_trigger {
        let intensity = ((left_trigger - pointer_x) / ramp).min(1.0);
        Some(
            -(SELECTION_SCROLL_MIN_STEP
                + intensity * (SELECTION_SCROLL_MAX_STEP - SELECTION_SCROLL_MIN_STEP)),
        )
    } else {
        None
    }
}

impl Render for DiffPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.prepare_split(window, cx);
        if self.focus_on_load && self.state.is_some() {
            self.focus(window, cx);
        }
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        let danger = cx.theme().danger;
        let warning = cx.theme().warning;

        let mut body = v_flex()
            .key_context("FileDiff")
            .size_full()
            .bg(bg)
            .text_color(fg)
            .on_action(cx.listener(|this, _: &NextChange, _, cx| this.move_change(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousChange, _, cx| this.move_change(false, cx)))
            // The two embedded editors each have a native Search binding.
            // Route that action to the shared cross-side search UI.
            .capture_action(cx.listener(
                |this, _: &gpui_kit::component::input::Search, window, cx| {
                    this.open_find(window, cx);
                    cx.stop_propagation();
                },
            ))
            .capture_action(cx.listener(
                |this, _: &gpui_kit::component::input::Escape, window, cx| {
                    if this.find_open && this.find.read(cx).focus_handle(cx).is_focused(window) {
                        this.close_find(window, cx);
                        cx.stop_propagation();
                    }
                },
            ))
            .on_action(cx.listener(|this, _: &OpenFind, window, cx| {
                this.open_find(window, cx);
            }));

        if let Some(banner) = self.commit_banner(cx) {
            body = body.child(banner);
        }
        body = body.child(self.mode_toolbar(cx));
        body = body.children(self.review_message(cx));
        if self.find_open {
            body = body.child(self.find_bar(cx));
        }

        if let Some(error) = self.error.clone() {
            body = body.child(
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(danger)
                    .child(error),
            );
        }

        if self.mode == DiffMode::Split && self.review.split.is_some() {
            return body.child(self.render_split(cx));
        }
        let highlights = self.find_highlights(cx);
        let content: AnyElement = if let Some(state) = &self.state {
            // The kit component renders its own file header (name, status,
            // +/− statistics, collapse) and owns selection, copy and
            // scrolling. The application toolbar owns mode and navigation.
            self.review_diff(state, cx)
                .span_highlights(highlights)
                .size_full()
                .into_any_element()
        } else if self.empty {
            let header = if self.is_commit() {
                EmptyHeader::new().title(EmptyTitle::new().child(tr("这个提交没有可显示的改动")))
            } else {
                let (title, description) = if self.is_comparison() {
                    (tr("两个文件内容一致"), tr("选中的两个文件没有差异"))
                } else {
                    (
                        tr("这个文件没有可显示的改动"),
                        tr("工作区与暂存区的这一侧内容一致"),
                    )
                };
                EmptyHeader::new()
                    .title(EmptyTitle::new().child(title))
                    .description(EmptyDescription::new().child(description))
            };
            Empty::new().size_full().header(header).into_any_element()
        } else if self.error.is_none() {
            let loading = if self.is_commit() {
                tr("正在读取提交…")
            } else {
                tr("正在读取 diff…")
            };
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(Label::new(loading).text_sm().text_color(warning))
                .into_any_element()
        } else {
            div().flex_1().into_any_element()
        };

        let viewport_for_layout = self.diff_viewport.clone();
        let weak_for_drag = cx.entity().downgrade();
        let viewport_for_drag = self.diff_viewport.clone();
        let selection_scroll_overlay = div()
            .debug_selector(|| "v1-diff-selection-autoscroll".into())
            .absolute()
            .inset_0()
            .child(
                canvas(
                    move |bounds, _, _| {
                        viewport_for_layout.set(Some(bounds));
                    },
                    move |_, _, window, _| {
                        let down_weak = weak_for_drag.clone();
                        let down_viewport = viewport_for_drag.clone();
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if phase.capture()
                                && event.button == MouseButton::Left
                                && down_viewport
                                    .get()
                                    .is_some_and(|bounds| bounds.contains(&event.position))
                                && let Some(state) = down_weak.upgrade()
                            {
                                state.update(cx, |this, cx| {
                                    this.begin_selection_drag(event.position, window, cx);
                                });
                            }
                        });

                        let move_weak = weak_for_drag.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                            if phase.capture()
                                && event.pressed_button == Some(MouseButton::Left)
                                && let Some(state) = move_weak.upgrade()
                            {
                                state.update(cx, |this, cx| {
                                    this.update_selection_drag(event.position, window, cx);
                                });
                            }
                        });

                        let up_weak = weak_for_drag;
                        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                            if phase.capture()
                                && event.button == MouseButton::Left
                                && let Some(state) = up_weak.upgrade()
                            {
                                state.update(cx, |this, _| this.stop_selection_auto_scroll());
                            }
                        });
                    },
                )
                .size_full(),
            );

        let viewer = div()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(content)
            .child(selection_scroll_overlay);
        body.child(viewer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::{Path, PathBuf},
        process::Command,
        time::{SystemTime, UNIX_EPOCH},
    };

    use gpui_kit::base::TextSelection;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{ElementId, Modifiers, TestAppContext, VisualTestContext, point};

    use std::sync::{Arc, Mutex};

    use cob_server_client::{Client, ClientIdentity};
    use cob_server_protocol::{
        ClientMessage, ErrorCode, FileBytes as ProtocolFileBytes, FilePathParams, GitDiffParams,
        GitDiffResult, GitShowParams, GitShowResult, METHOD_FILES_READ_BYTES, METHOD_GIT_DIFF,
        METHOD_GIT_SHOW, METHOD_WORKSPACE_OPEN, PROTOCOL_VERSION, PlatformInfo, ProtocolError,
        ServerMessage, WorkspaceInfo, decode, encode, encode_file_bytes,
    };
    use serde_json::Value;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
    use tokio::task::JoinHandle;

    type ScriptReply = Result<Value, ProtocolError>;
    type RequestLog = Arc<Mutex<Vec<(String, Value)>>>;

    async fn read_wire<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Option<Vec<u8>> {
        let mut frame = Vec::new();
        let read = reader.read_until(b'\n', &mut frame).await.unwrap();
        if read == 0 {
            return None;
        }
        if frame.last() == Some(&b'\n') {
            frame.pop();
        }
        if frame.last() == Some(&b'\r') {
            frame.pop();
        }
        Some(frame)
    }

    async fn send_wire<W: AsyncWriteExt + Unpin>(writer: &mut W, message: &ServerMessage) {
        let mut bytes = encode(message).unwrap();
        bytes.push(b'\n');
        writer.write_all(&bytes).await.unwrap();
        writer.flush().await.unwrap();
    }

    async fn scripted_server(
        stream: DuplexStream,
        requests: RequestLog,
        handler: Arc<dyn Fn(&str, Value) -> ScriptReply + Send + Sync>,
    ) {
        let (read_half, mut write_half) = tokio::io::split(stream);
        let mut reader = BufReader::new(read_half);
        let hello = read_wire(&mut reader).await.expect("hello frame");
        match decode::<ClientMessage>(&hello).unwrap() {
            ClientMessage::Hello {
                protocol_version, ..
            } => assert_eq!(protocol_version, PROTOCOL_VERSION),
            other => panic!("expected Hello, got {other:?}"),
        }
        send_wire(
            &mut write_half,
            &ServerMessage::Welcome {
                protocol_version: PROTOCOL_VERSION,
                server_version: "0.2.4".into(),
                platform: PlatformInfo::current(),
                capabilities: vec!["files".into(), "workspace".into(), "git".into()],
                heartbeat_interval_ms: 15_000,
            },
        )
        .await;
        while let Some(frame) = read_wire(&mut reader).await {
            match decode::<ClientMessage>(&frame).unwrap() {
                ClientMessage::Request { id, method, params } => {
                    requests
                        .lock()
                        .unwrap()
                        .push((method.clone(), params.clone()));
                    let result = if method == METHOD_WORKSPACE_OPEN {
                        Ok(serde_json::to_value(WorkspaceInfo {
                            id: "ws-7".into(),
                            root: "/srv/project".into(),
                            name: "project".into(),
                            generation: 4,
                        })
                        .unwrap())
                    } else {
                        handler(&method, params)
                    };
                    let reply = match result {
                        Ok(result) => ServerMessage::response_ok(id, result),
                        Err(error) => ServerMessage::response_err(id, error),
                    };
                    send_wire(&mut write_half, &reply).await;
                }
                ClientMessage::Ping { id } => {
                    send_wire(&mut write_half, &ServerMessage::Pong { id }).await;
                }
                ClientMessage::Pong { .. } | ClientMessage::Cancel { .. } => {}
                ClientMessage::Goodbye => break,
                ClientMessage::Hello { .. } => panic!("duplicate hello"),
            }
        }
    }

    async fn open_server_fs(
        handler: impl Fn(&str, Value) -> ScriptReply + Send + Sync + 'static,
    ) -> (ServerFs, RequestLog, JoinHandle<()>) {
        let (client_side, server_side) = duplex(256 * 1024);
        let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
        let server = tokio::spawn(scripted_server(
            server_side,
            requests.clone(),
            Arc::new(handler),
        ));
        let (client, welcome) = Client::connect(client_side, ClientIdentity::default())
            .await
            .unwrap();
        assert_eq!(welcome.protocol_version, PROTOCOL_VERSION);
        let fs = ServerFs::open(Arc::new(client), "/srv/project")
            .await
            .unwrap();
        (fs, requests, server)
    }

    fn recorded_params(requests: &RequestLog, method: &str) -> Vec<Value> {
        requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == method)
            .map(|(_, params)| params.clone())
            .collect()
    }

    struct DiffPaneHarness {
        pane: Entity<DiffPane>,
    }

    impl Render for DiffPaneHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.pane.clone())
        }
    }

    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn long_diff_repository() -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("tmp")
            .join(format!(
                "diff-selection-autoscroll-{}-{unique}",
                std::process::id()
            ));
        fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &["config", "user.name", "CobDeck Test"]);
        git(&root, &["config", "user.email", "test@cobdeck.invalid"]);

        let prefix = "0123456789abcdef";
        let old = format!("{}old\n", prefix.repeat(160));
        let new = format!("{}new\n", prefix.repeat(160));
        fs::write(root.join("long.txt"), old).unwrap();
        git(&root, &["add", "long.txt"]);
        git(&root, &["commit", "--quiet", "-m", "baseline"]);
        fs::write(root.join("long.txt"), new).unwrap();
        root
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            _ = window.draw(cx);
        });
    }

    fn source_lefts(cx: &mut VisualTestContext) -> Vec<Pixels> {
        cx.update(|window, _| {
            gpui_kit::base::test_support::find_all(window, &[], &ElementId::from("source"))
                .into_iter()
                .map(|source| source.bounds().left())
                .collect()
        })
    }

    #[test]
    fn preference_mode_maps_to_each_kit_diff_layout() {
        assert_eq!(kit_diff_mode(DiffViewMode::Unified), DiffMode::Unified);
        assert_eq!(kit_diff_mode(DiffViewMode::Split), DiffMode::Split);
        assert_eq!(
            preference_diff_mode(DiffMode::Unified),
            DiffViewMode::Unified
        );
        assert_eq!(preference_diff_mode(DiffMode::Split), DiffViewMode::Split);
    }

    #[test]
    fn local_file_comparison_reuses_the_diff_model_in_selection_order() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("left.rs"), "left\n").unwrap();
        fs::write(root.path().join("right.rs"), "right\n").unwrap();
        let fs = LocalFs::new(root.path()).unwrap();

        let diff = load_local_comparison(&fs, "left.rs", "right.rs")
            .unwrap()
            .unwrap();

        assert!(diff.is_comparison);
        assert_eq!(diff.old_path, "left.rs");
        assert_eq!(diff.path, "right.rs");
        let patch = cob_git::unified_patch(&diff).unwrap();
        assert!(
            patch.starts_with("--- a/left.rs\n+++ b/right.rs\n"),
            "{patch}"
        );
        assert_eq!(
            comparison_title("src/a.rs", "tests/b.rs").as_ref(),
            "a.rs ↔ b.rs"
        );
    }

    #[test]
    fn horizontal_selection_autoscroll_ramps_only_near_visible_edges() {
        let bounds = Bounds::from_corners(
            Point {
                x: px(10.0),
                y: px(20.0),
            },
            Point {
                x: px(210.0),
                y: px(120.0),
            },
        );
        assert_eq!(
            horizontal_selection_autoscroll_delta(px(110.0), bounds),
            None
        );

        let inside_right = horizontal_selection_autoscroll_delta(px(200.0), bounds).unwrap();
        let beyond_right = horizontal_selection_autoscroll_delta(px(400.0), bounds).unwrap();
        assert!(inside_right > px(0.0));
        assert_eq!(beyond_right, SELECTION_SCROLL_MAX_STEP);
        assert!(beyond_right > inside_right);

        let beyond_left = horizontal_selection_autoscroll_delta(px(-100.0), bounds).unwrap();
        assert_eq!(beyond_left, -SELECTION_SCROLL_MAX_STEP);
    }

    #[gpui_kit::test]
    fn split_diff_expands_real_context_and_keeps_rows_in_sync(cx: &mut TestAppContext) {
        use gpui_kit::base::test_support::find_all;
        use std::time::{Duration, Instant};
        fn paint(cx: &mut VisualTestContext) {
            cx.run_until_parked();
            cx.update(|window, cx| {
                for _ in 0..4 {
                    window.draw(cx).clear(cx);
                    window.simulate_next_frame(cx);
                }
            });
        }
        fn click(cx: &mut VisualTestContext, id: impl Into<ElementId>) {
            let id = id.into();
            let center = cx.update(|window, _| {
                find_all(window, &[], &id)
                    .first()
                    .unwrap_or_else(|| panic!("missing {id:?}"))
                    .bounds()
                    .center()
            });
            cx.simulate_click(center, Modifiers::default());
            paint(cx);
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::app::bind_keys(cx);
            prefs::install(cx);
            cx.global_mut::<Prefs>().diff_mode = DiffViewMode::Split;
            cx.global_mut::<Prefs>().auto_save = prefs::AutoSaveMode::Off;
        });
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "--quiet"]);
        git(root, &["config", "core.autocrlf", "false"]);
        let base = (0..120)
            .map(|i| match i {
                1 => "fn example() {\n".to_owned(),
                117 => "}\n".to_owned(),
                _ => format!("// 第 {i} 行\n"),
            })
            .collect::<String>();
        let work = base
            .replace(
                "// 第 11 行\n",
                &format!("// 新增一行\n// {}\n", "长行 ".repeat(95)),
            )
            .replace("// 第 86 行\n", "// 编辑后\n");
        fs::write(root.join("lib.rs"), &base).unwrap();
        git(root, &["add", "lib.rs"]);
        fs::write(root.join("lib.rs"), &work).unwrap();
        let backend = Backend::local(root).unwrap();
        let slot = Rc::new(std::cell::RefCell::new(None));
        let view = slot.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let pane =
                cx.new(|cx| DiffPane::new(backend, "lib.rs".into(), None, false, window, cx));
            *view.borrow_mut() = Some(pane.clone());
            let harness = cx.new(|_| DiffPaneHarness { pane });
            gpui_kit::base::Root::new(harness, window, cx)
        });
        cx.simulate_resize(gpui_kit::size(px(1320.), px(760.)));
        let pane = slot.borrow_mut().take().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let [left, right] = loop {
            paint(cx);
            if let Some(states) = cx.update(|_, cx| pane.read(cx).split_states()) {
                break states;
            }
            assert!(Instant::now() < deadline, "split view has not loaded");
            std::thread::sleep(Duration::from_millis(10));
        };
        let aligned = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let l = left.read(cx).display_map();
                let r = right.read(cx).display_map();
                for (a, b) in [(0, 0), (11, 11), (12, 13), (86, 87), (119, 120)] {
                    assert_eq!(
                        l.buffer_line_to_display_row(a),
                        r.buffer_line_to_display_row(b),
                        "line pair {a}/{b}"
                    );
                }
            })
        };
        cx.update(|window, cx| {
            assert_eq!(left.read(cx).text().to_string(), base);
            assert_eq!(right.read(cx).text().to_string(), work);
            for state in [&left, &right] {
                assert_eq!(state.read(cx).display_map().folded_ranges().len(), 3);
            }
            for (index, line) in [(0, 11), (1, 87)] {
                let rail =
                    find_all(window, &[], &("hunk-stage", index as usize).into())[0].bounds();
                let row = right.read(cx).row_bounds(line).unwrap();
                assert!(
                    (rail.center().y - row.center().y).abs() < px(3.),
                    "rail {rail:?} and row {row:?}"
                );
            }
        });
        aligned(cx);
        click(cx, ("diff-expand", 1usize));
        cx.update(|_, cx| {
            for state in [&left, &right] {
                let map = state.read(cx).display_map();
                assert_eq!(map.folded_ranges().len(), 2);
                assert!(map.buffer_line_to_display_row_range(55).is_some());
            }
        });
        click(cx, "diff-context");
        cx.update(|_, cx| {
            for state in [&left, &right] {
                assert!(state.read(cx).display_map().folded_ranges().is_empty());
            }
            right.update(cx, |s, cx| s.set_scroll_y_f64(-700., cx));
        });
        paint(cx);
        cx.update(|_, cx| {
            assert!(right.read(cx).scroll_y_f64() < -600.);
            assert!((left.read(cx).scroll_y_f64() - right.read(cx).scroll_y_f64()).abs() < 1.);
        });
        click(cx, "diff-wrap");
        paint(cx);
        aligned(cx);
        click(cx, "diff-context");
        cx.update(|window, cx| pane.update(cx, |pane, cx| pane.focus(window, cx)));
        cx.simulate_keystrokes("ctrl-f");
        paint(cx);
        cx.update(|window, cx| {
            assert!(pane.read(cx).find_open);
            assert!(
                pane.read(cx)
                    .find
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            );
        });
        cx.simulate_input("第 55 行");
        paint(cx);
        cx.update(|_, cx| {
            assert_eq!(pane.read(cx).find_matches.len(), 1);
            assert!(left.read(cx).row_bounds(55).is_some());
            assert!(right.read(cx).row_bounds(56).is_some());
        });
        aligned(cx);
        // Edit a line that was initially hidden. A live diff must not move
        // the insertion point back to the first hit in the open find bar.
        let offset = cx.update(|window, cx| {
            right.update(cx, |s, cx| {
                use gpui_kit::component::input::RopeExt as _;
                let offset = s.text().line_start_offset(56);
                s.focus(window, cx);
                s.set_selected_range(offset..offset, cx);
                offset
            })
        });
        cx.simulate_input("新增 ");
        paint(cx);
        cx.background_executor
            .advance_clock(Duration::from_millis(200));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            paint(cx);
            if cx.update(|_, cx| {
                pane.read(cx)
                    .review
                    .split
                    .as_ref()
                    .unwrap()
                    .source
                    .hunks
                    .len()
                    == 3
            }) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the new edit should create a third hunk"
            );
        }
        cx.update(|window, cx| {
            assert_eq!(right.read(cx).cursor(), offset + "新增 ".len());
            assert_eq!(pane.read(cx).find_matches.len(), 2);
            assert!(find_all(window, &[], &("hunk-stage", 0usize).into()).is_empty());
            let toggle = find_all(window, &[], &"v1-diff-mode".into());
            assert_eq!(toggle.len(), 1);
            assert_eq!(toggle[0].disabled(), Some(true));
        });
        cx.simulate_keystrokes("ctrl-z");
        paint(cx);
        cx.update(|window, cx| {
            assert_eq!(right.read(cx).text().to_string(), work);
            assert_eq!(
                pane.read(cx)
                    .review
                    .split
                    .as_ref()
                    .unwrap()
                    .source
                    .hunks
                    .len(),
                2
            );
            assert_eq!(pane.read(cx).find_matches.len(), 1);
            pane.read(cx)
                .find
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        });
        cx.simulate_keystrokes("escape");
        paint(cx);
        cx.update(|_, cx| assert!(!pane.read(cx).find_open));
        for side in [0usize, 1] {
            click(cx, ("diff-split-path", side));
            cx.update(|_, cx| {
                assert_eq!(
                    cx.read_from_clipboard()
                        .and_then(|item| item.text())
                        .as_deref(),
                    Some("lib.rs")
                );
            });
        }
        for expected in [DiffViewMode::Unified, DiffViewMode::Split] {
            click(cx, "v1-diff-mode");
            cx.update(|_, cx| {
                assert_eq!(pane.read(cx).mode, kit_diff_mode(expected));
                assert_eq!(cx.global::<Prefs>().diff_mode, expected);
            });
        }
    }

    #[gpui_kit::test]
    fn clicking_the_diff_header_path_copies_it_and_confirms(cx: &mut TestAppContext) {
        use gpui_kit::base::test_support::find_all;
        use gpui_kit::component::WindowExt as _;
        use std::time::{Duration, Instant};

        cx.update(|cx| {
            gpui_kit::init(cx);
            prefs::install(cx);
            cx.global_mut::<Prefs>().diff_mode = DiffViewMode::Unified;
        });
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "--quiet"]);
        git(root, &["config", "core.autocrlf", "false"]);
        fs::write(root.join("lib.rs"), "fn old() {}\n").unwrap();
        git(root, &["add", "lib.rs"]);
        fs::write(root.join("lib.rs"), "fn new() {}\n").unwrap();
        let backend = Backend::local(root).unwrap();
        let slot = Rc::new(std::cell::RefCell::new(None));
        let view = slot.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let pane =
                cx.new(|cx| DiffPane::new(backend, "lib.rs".into(), None, false, window, cx));
            *view.borrow_mut() = Some(pane.clone());
            let harness = cx.new(|_| DiffPaneHarness { pane });
            gpui_kit::base::Root::new(harness, window, cx)
        });
        cx.simulate_resize(gpui_kit::size(px(1000.), px(700.)));
        let pane = slot.borrow_mut().take().unwrap();
        let id = diff_file_path_id("lib.rs");
        let deadline = Instant::now() + Duration::from_secs(10);
        let center = loop {
            draw(cx);
            if let Some(center) = cx.update(|window, _| {
                find_all(window, &[], &id)
                    .first()
                    .map(|element| element.bounds().center())
            }) {
                break center;
            }
            assert!(Instant::now() < deadline, "diff header has not appeared");
            std::thread::sleep(Duration::from_millis(10));
        };
        cx.simulate_click(center, Modifiers::default());
        draw(cx);
        cx.update(|window, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("lib.rs")
            );
            assert_eq!(window.notifications(cx).len(), 1);
            assert!(pane.read(cx).state.is_some());
        });
    }

    #[gpui_kit::test]
    fn dragging_a_diff_selection_past_the_right_edge_scrolls_and_extends(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            prefs::install(cx);
            cx.global_mut::<Prefs>().diff_mode = DiffViewMode::Unified;
        });
        // Git completes on the desktop runtime, which may wake GPUI from another thread.
        cx.executor().allow_parking();
        let root = long_diff_repository();
        let backend = Backend::local(&root).unwrap();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let pane = cx
                .new(|cx| DiffPane::new(backend, "long.txt".to_string(), None, false, window, cx));
            let harness = cx.new(|_| DiffPaneHarness { pane });
            gpui_kit::base::Root::new(harness, window, cx)
        });
        // Backend reads complete on the OS worker pool, outside GPUI's
        // deterministic executor. Wait for actual geometry before dragging.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let source = loop {
            draw(cx);
            if let Some(bounds) = cx.update(|window, _| {
                gpui_kit::base::test_support::find_all(window, &[], &ElementId::from("source"))
                    .into_iter()
                    .map(|source| source.bounds())
                    .find(|bounds| bounds.size.width > px(1000.0))
            }) {
                break bounds;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the long source line is painted"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let body = cx
            .debug_bounds("v1-diff-selection-autoscroll")
            .expect("the diff viewport is painted");
        let before = source_lefts(cx);
        let start = point(source.left() + px(4.0), source.center().y);
        let edge = point(body.right() - px(2.0), source.center().y);

        cx.update(|window, cx| {
            window.dispatch_event(
                MouseDownEvent {
                    position: start,
                    button: MouseButton::Left,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }
                .to_platform_input(),
                cx,
            );
            window.render_frame(cx);
            window.dispatch_event(
                MouseMoveEvent {
                    position: edge,
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::default(),
                }
                .to_platform_input(),
                cx,
            );
            window.render_frame(cx);
        });
        draw(cx);
        let initially_selected = cx.update(TextSelection::selected_text);
        assert!(
            !initially_selected.is_empty(),
            "no selection from {start:?} to {edge:?}; source={source:?}, body={body:?}"
        );

        cx.executor()
            .advance_clock(std::time::Duration::from_millis(240));
        cx.run_until_parked();
        draw(cx);

        let after = source_lefts(cx);
        assert!(
            before
                .iter()
                .zip(&after)
                .any(|(before, after)| after < before),
            "the held selection must scroll the code: {before:?} -> {after:?}"
        );
        let selected = cx.update(TextSelection::selected_text);
        assert!(
            selected.len() > initially_selected.len(),
            "the selection must extend into revealed text: {} -> {} bytes",
            initially_selected.len(),
            selected.len()
        );
        cx.update(|window, cx| {
            window.dispatch_event(
                MouseUpEvent {
                    position: edge,
                    button: MouseButton::Left,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                }
                .to_platform_input(),
                cx,
            );
            window.render_frame(cx);
        });
    }

    #[test]
    fn diff_find_matches_both_sides_case_insensitively() {
        let patch = concat!(
            "diff --git a/src/lib.rs b/src/lib.rs\n",
            "--- a/src/lib.rs\n",
            "+++ b/src/lib.rs\n",
            "@@ -1,2 +1,3 @@\n",
            " keep\n",
            "-oldValue\n",
            "+NewValue\n",
            "+NewValueAgain\n",
        );
        let files = DiffFile::parse(patch).unwrap();

        let added = diff_find_matches(patch, &files, "newvalue");
        assert_eq!(added.len(), 2);
        assert_eq!(added[0].position.side(), DiffSide::Modified);
        assert_eq!(added[0].position.line(), 2);
        assert_eq!(added[0].span, 0..8);

        let removed = diff_find_matches(patch, &files, "OLDVALUE");
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].position.side(), DiffSide::Original);
        assert_eq!(removed[0].position.line(), 2);

        let context = diff_find_matches(patch, &files, "keep");
        assert_eq!(context.len(), 1);
        assert_eq!(context[0].position.side(), DiffSide::Modified);
        assert_eq!(context[0].position.line(), 1);
        assert_eq!(
            context[0].counterpart.as_ref().map(DiffLinePosition::side),
            Some(DiffSide::Original)
        );

        assert!(diff_find_matches(patch, &files, "").is_empty());
        assert!(diff_find_matches(patch, &files, "missing").is_empty());
    }

    #[test]
    fn find_navigation_wraps_in_both_directions() {
        assert_eq!(next_match_index(0, 0, false), None);
        assert_eq!(next_match_index(0, 3, false), Some(1));
        assert_eq!(next_match_index(2, 3, false), Some(0));
        assert_eq!(next_match_index(0, 3, true), Some(2));
        assert_eq!(next_match_index(1, 3, true), Some(0));
    }

    #[test]
    fn remote_patch_documents_classify_empty_text_binary_and_truncation() {
        assert_eq!(remote_patch_document(b"", false), DiffDocument::Empty);

        let patch = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(
            remote_patch_document(patch.as_bytes(), false),
            DiffDocument::Patch(patch.to_string())
        );

        let binary = "diff --git a/a.bin b/a.bin\nBinary files a/a.bin and b/a.bin differ\n";
        assert_eq!(
            remote_patch_document(binary.as_bytes(), false),
            DiffDocument::Binary
        );
        assert_eq!(
            remote_patch_document(&vec![b'x'; REMOTE_DIFF_LIMIT], false),
            DiffDocument::Truncated
        );
    }

    #[test]
    fn file_diff_documents_keep_the_existing_local_empty_and_binary_rules() {
        assert_eq!(diff_document(None), DiffDocument::Empty);
        let added = FileDiff::build("new.txt", "new.txt", false, None, Some(b"new\n"), false);
        assert!(matches!(diff_document(Some(added)), DiffDocument::Patch(_)));
        let binary = FileDiff::build("a.bin", "a.bin", false, Some(b"a\0b"), Some(b"a\0c"), false);
        assert_eq!(diff_document(Some(binary)), DiffDocument::Binary);
    }

    #[tokio::test]
    async fn local_commit_document_carries_header_and_multi_file_patch() {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "--quiet"]);
        git(root.path(), &["config", "user.name", "CobDeck Test"]);
        git(
            root.path(),
            &["config", "user.email", "test@cobdeck.invalid"],
        );
        fs::write(root.path().join("a.txt"), "one\n").unwrap();
        git(root.path(), &["add", "."]);
        git(root.path(), &["commit", "--quiet", "-m", "baseline"]);

        fs::write(root.path().join("a.txt"), "two\n").unwrap();
        fs::write(root.path().join("a.bin"), b"\x00\x01").unwrap();
        git(root.path(), &["add", "."]);
        git(
            root.path(),
            &["commit", "--quiet", "-m", "change both\n\nbody line"],
        );

        let backend = Backend::local(root.path()).unwrap();
        let detail = commit_detail_from_protocol(backend.git_show("HEAD").resolve().await.unwrap());
        assert_eq!(detail.message, "change both\n\nbody line");
        let document = commit_document(detail);
        let DiffDocument::Commit { header, patch } = &document else {
            panic!("commit loads as a commit document");
        };
        assert_eq!(header.author, "CobDeck Test <test@cobdeck.invalid>");
        assert!(!header.date.is_empty());
        let files = DiffFile::parse(patch).unwrap();
        assert!(files.iter().any(|file| file.path().as_ref() == "a.txt"));
        assert!(files.iter().any(|file| file.path().as_ref() == "a.bin"));

        git(
            root.path(),
            &["commit", "--quiet", "--allow-empty", "-m", "empty"],
        );
        let empty = load_git_commit(&backend, "HEAD").await.unwrap();
        assert!(matches!(empty, DiffDocument::Commit { patch, .. } if patch.is_empty()));
        // In-process commit details never cross a protocol frame.
        fs::write(
            root.path().join("large.txt"),
            "x".repeat(REMOTE_DIFF_LIMIT + 1),
        )
        .unwrap();
        git(root.path(), &["add", "large.txt"]);
        git(root.path(), &["commit", "--quiet", "-m", "large"]);
        let large = load_git_commit(&backend, "HEAD").await.unwrap();
        assert!(
            matches!(large, DiffDocument::Commit { patch,.. } if patch.len()>REMOTE_DIFF_LIMIT)
        );
    }

    #[tokio::test]
    async fn remote_edits_require_complete_context_and_matching_file_metadata() {
        use cob_server_protocol::{FileContent, LineEnding, METHOD_FILES_READ, TextEncoding};
        let (server, requests, _task) = open_server_fs(|method, params| {
            let path = params["path"].as_str().unwrap();
            match method {
                METHOD_GIT_DIFF => {
                    let mut result = serde_json::json!({
                        "workspace_id":"ws-7", "path":path, "staged":false, "generation":4,
                        "text":"--- a/f\n+++ b/f\n@@ -2,1 +2,1 @@\n-old\n+new\n",
                        "review_id":"example", "binary":false, "truncated":false,
                    });
                    if path != "legacy" {
                        result["context"] = serde_json::json!({
                            "patch":"--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@\n top\n-old\n+new\n end\n",
                            "old_final_lf":true, "new_final_lf":false,
                        });
                    }
                    Ok(result)
                }
                METHOD_FILES_READ => Ok(serde_json::to_value(FileContent {
                    workspace_id: "ws-7".into(),
                    path: if path == "different" {
                        "elsewhere".into()
                    } else {
                        path.into()
                    },
                    etag: "checked".into(),
                    mtime: 2,
                    size: 16,
                    line_count: 3,
                    language: "text".into(),
                    binary: false,
                    image: false,
                    truncated: path == "partial",
                    encoding: TextEncoding::Utf8Bom,
                    eol: LineEnding::Crlf,
                    text: if path == "changed" {
                        "later".into()
                    } else {
                        "top\nnew\nend".into()
                    },
                })
                .unwrap()),
                other => panic!("unexpected request {other}"),
            }
        })
        .await;
        let fs = Backend::Server(server);
        for path in ["legacy", "changed", "partial", "different", "current"] {
            let document = load_git_diff(&fs, path, None, false).await.unwrap();
            assert!(document.patch_text().unwrap().contains("+new"));
            assert!(working_copy(&fs, path, true, &document).await.is_none());
            let file = working_copy(&fs, path, false, &document).await;
            if path == "current" {
                let file = file.unwrap();
                assert_eq!(file.text, "top\nnew\nend");
                assert_eq!(file.etag, "checked");
                assert_eq!(file.encoding, cob_fs::TextEncoding::Utf8Bom);
                assert_eq!(file.eol, cob_fs::LineEnding::Crlf);
            } else {
                assert!(file.is_none(), "{path}");
            }
        }
        // Staged comparisons and legacy reviews never fetch an editable file.
        assert_eq!(recorded_params(&requests, METHOD_FILES_READ).len(), 4);
    }

    #[tokio::test]
    async fn server_diff_documents_map_empty_text_binary_and_truncated() {
        const PATCH: &str =
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-a\n+b\n";
        let (fs, requests, _server) = open_server_fs(|method, params| {
            assert_eq!(method, METHOD_GIT_DIFF);
            let params: GitDiffParams = serde_json::from_value(params).unwrap();
            let result = match params.path.as_str() {
                "empty.txt" => GitDiffResult {
                    context: None,
                    review_id: None,
                    workspace_id: params.workspace_id,
                    generation: 4,
                    path: params.path,
                    staged: params.staged,
                    text: String::new(),
                    binary: false,
                    truncated: false,
                },
                "text.txt" | "renamed.txt" => GitDiffResult {
                    context: None,
                    review_id: None,
                    workspace_id: params.workspace_id,
                    generation: 4,
                    path: params.path,
                    staged: params.staged,
                    text: PATCH.into(),
                    binary: false,
                    truncated: false,
                },
                "binary.bin" => GitDiffResult {
                    context: None,
                    review_id: None,
                    workspace_id: params.workspace_id,
                    generation: 4,
                    path: params.path,
                    staged: params.staged,
                    text: "Binary files a/binary.bin and b/binary.bin differ\n".into(),
                    binary: true,
                    truncated: false,
                },
                "truncated.txt" => GitDiffResult {
                    context: None,
                    review_id: None,
                    workspace_id: params.workspace_id,
                    generation: 4,
                    path: params.path,
                    staged: params.staged,
                    text: PATCH.into(),
                    binary: true,
                    truncated: true,
                },
                other => {
                    return Err(ProtocolError::new(
                        ErrorCode::NotFound,
                        format!("not found: {other}"),
                    ));
                }
            };
            Ok(serde_json::to_value(result).unwrap())
        })
        .await;

        assert_eq!(
            load_git_diff(&Backend::Server(fs.clone()), "empty.txt", None, false)
                .await
                .unwrap(),
            DiffDocument::Empty
        );
        assert_eq!(
            load_git_diff(&Backend::Server(fs.clone()), "text.txt", None, true)
                .await
                .unwrap(),
            DiffDocument::Patch(PATCH.to_string())
        );
        assert_eq!(
            load_git_diff(&Backend::Server(fs.clone()), "binary.bin", None, false)
                .await
                .unwrap(),
            DiffDocument::Binary
        );
        assert_eq!(
            load_git_diff(&Backend::Server(fs.clone()), "truncated.txt", None, false)
                .await
                .unwrap(),
            DiffDocument::Truncated
        );
        assert_eq!(
            load_git_diff(
                &Backend::Server(fs.clone()),
                "renamed.txt",
                Some("old.txt"),
                false
            )
            .await
            .unwrap(),
            DiffDocument::Patch(PATCH.to_string())
        );
        assert_eq!(
            load_git_diff(&Backend::Server(fs.clone()), "missing.txt", None, false)
                .await
                .unwrap_err(),
            "not found: missing.txt"
        );

        let params: Vec<GitDiffParams> = recorded_params(&requests, METHOD_GIT_DIFF)
            .into_iter()
            .map(|params| serde_json::from_value(params).unwrap())
            .collect();
        assert_eq!(params.len(), 6);
        assert_eq!(params[0].workspace_id, "ws-7");
        assert_eq!(params[1].path, "text.txt");
        assert!(params[1].staged);
        assert_eq!(params[1].orig_path, None);
        assert_eq!(params[4].path, "renamed.txt");
        assert_eq!(params[4].orig_path.as_deref(), Some("old.txt"));
        assert!(!params[4].staged);
    }

    #[tokio::test]
    async fn server_commit_documents_pass_metadata_and_report_truncation() {
        let (fs, requests, _server) = open_server_fs(|method, params| {
            assert_eq!(method, METHOD_GIT_SHOW);
            let params: GitShowParams = serde_json::from_value(params).unwrap();
            let result = match params.revision.as_str() {
                "HEAD~1" => GitShowResult {
                    workspace_id: params.workspace_id,
                    generation: 4,
                    hash: "abc1234".into(),
                    author: "Ada <ada@example.com>".into(),
                    date: "2026-12-19T10:00:00+08:00".into(),
                    message: "subject\n\nbody line".into(),
                    patch: "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n"
                        .into(),
                    truncated: false,
                },
                "big" => GitShowResult {
                    workspace_id: params.workspace_id,
                    generation: 4,
                    hash: "abc1234".into(),
                    author: "Ada <ada@example.com>".into(),
                    date: "2026-12-19T10:00:00+08:00".into(),
                    message: "big commit".into(),
                    patch: "diff --git a/big b/big\n".into(),
                    truncated: true,
                },
                other => {
                    return Err(ProtocolError::new(
                        ErrorCode::NotFound,
                        format!("not found: {other}"),
                    ));
                }
            };
            Ok(serde_json::to_value(result).unwrap())
        })
        .await;

        let document = load_git_commit(&Backend::Server(fs.clone()), "HEAD~1")
            .await
            .unwrap();
        let DiffDocument::Commit { header, patch } = &document else {
            panic!("expected commit document");
        };
        assert_eq!(header.hash, "abc1234");
        assert_eq!(header.author, "Ada <ada@example.com>");
        assert_eq!(header.date, "2026-12-19T10:00:00+08:00");
        assert_eq!(header.message, "subject\n\nbody line");
        assert!(patch.contains("@@ -1 +1 @@"), "{patch}");
        assert_eq!(
            load_git_commit(&Backend::Server(fs.clone()), "big")
                .await
                .unwrap(),
            DiffDocument::Truncated
        );
        assert_eq!(
            load_git_commit(&Backend::Server(fs.clone()), "missing")
                .await
                .unwrap_err(),
            "not found: missing"
        );

        let params: Vec<GitShowParams> = recorded_params(&requests, METHOD_GIT_SHOW)
            .into_iter()
            .map(|params| serde_json::from_value(params).unwrap())
            .collect();
        assert_eq!(params.len(), 3);
        assert_eq!(params[0].workspace_id, "ws-7");
        assert_eq!(params[0].revision, "HEAD~1");
        assert_eq!(params[1].revision, "big");
        assert_eq!(params[2].revision, "missing");
    }

    #[tokio::test]
    async fn server_comparison_reads_bytes_and_maps_too_large_and_errors() {
        let (fs, requests, _server) = open_server_fs(|_method, params| {
            let params: FilePathParams = serde_json::from_value(params).unwrap();
            match params.path.as_str() {
                "left.rs" => Ok(serde_json::to_value(ProtocolFileBytes {
                    workspace_id: params.workspace_id,
                    path: params.path,
                    etag: "etag-left".into(),
                    mtime: 1,
                    size: 5,
                    data: encode_file_bytes(b"left\n"),
                })
                .unwrap()),
                "right.rs" => Ok(serde_json::to_value(ProtocolFileBytes {
                    workspace_id: params.workspace_id,
                    path: params.path,
                    etag: "etag-right".into(),
                    mtime: 2,
                    size: 6,
                    data: encode_file_bytes(b"right\n"),
                })
                .unwrap()),
                "big.bin" => Err(ProtocolError::new(
                    ErrorCode::TooLarge,
                    "file exceeds the 8388608-byte inline limit: big.bin",
                )),
                other => Err(ProtocolError::new(
                    ErrorCode::NotFound,
                    format!("not found: {other}"),
                )),
            }
        })
        .await;

        let diff = load_server_comparison(&fs, "left.rs", "right.rs")
            .await
            .unwrap()
            .unwrap();
        assert!(diff.is_comparison);
        assert_eq!(diff.old_path, "left.rs");
        assert_eq!(diff.path, "right.rs");
        let patch = cob_git::unified_patch(&diff).unwrap();
        assert!(
            patch.starts_with("--- a/left.rs\n+++ b/right.rs\n"),
            "{patch}"
        );
        assert_eq!(diff_document(Some(diff)), DiffDocument::Patch(patch));

        let left_too_large = load_server_comparison(&fs, "big.bin", "right.rs")
            .await
            .unwrap()
            .unwrap();
        assert!(left_too_large.truncated);
        assert_eq!(diff_document(Some(left_too_large)), DiffDocument::Truncated);

        let right_too_large = load_server_comparison(&fs, "left.rs", "big.bin")
            .await
            .unwrap()
            .unwrap();
        assert!(right_too_large.truncated);

        let error = load_server_comparison(&fs, "missing.rs", "right.rs")
            .await
            .unwrap_err();
        assert_eq!(
            error,
            comparison_read_error("missing.rs", FsError::NotFound("missing.rs".into()))
        );

        let params: Vec<FilePathParams> = recorded_params(&requests, METHOD_FILES_READ_BYTES)
            .into_iter()
            .map(|params| serde_json::from_value(params).unwrap())
            .collect();
        let paths: Vec<&str> = params.iter().map(|params| params.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "left.rs",
                "right.rs",
                "big.bin",
                "right.rs",
                "left.rs",
                "big.bin",
                "missing.rs",
            ]
        );
        assert!(params.iter().all(|params| params.workspace_id == "ws-7"));
    }
}
