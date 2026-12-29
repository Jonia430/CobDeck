//! An editable file tab built on the gpui-kit code editor.
//!
//! `EditorState` owns the text, selection, undo history, scrolling, line
//! numbers, find and the context menu. This pane owns the facts about the file
//! on disk — the saved baseline, etag, encoding and line ending — and the
//! rules that keep a save from silently losing work:
//!
//! - editing marks the tab dirty, and an undo back to the saved text cleans it;
//! - a save writes through `cob-fs`'s sibling-temp-then-rename path with the
//!   expected etag, restoring the original BOM, UTF-16 endianness and EOL;
//! - an external change reloads a clean buffer and asks a dirty one;
//! - a failed etag check surfaces Reload / Force instead of overwriting.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cob_fs::{FileContent, FsError, WriteResult};
use gpui_kit::assets::IconName;
use gpui_kit::base::input::{Rope, RopeExt};
use gpui_kit::base::text::{TextView, TextViewState, TextViewStyle};
use gpui_kit::component::Theme;
use gpui_kit::component::highlighter::{GrammarConfig, LanguageRegistry};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Editor, EditorState, GutterStyle, InputEvent},
    label::Label,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Bounds, Context, Corners, CursorStyle, DragMoveEvent, Entity, EventEmitter,
    FocusHandle, HighlightStyle, ImgResourceLoader, ListOffset, MouseButton, MouseDownEvent,
    Pixels, Point, Render, Resource, ScrollDelta, ScrollEvent, SharedString, Size, Subscription,
    Window, canvas, div, px, relative,
};

use crate::backend::Backend;
use crate::search_model::SearchLocation;
use crate::editor_model::{DiskVerdict, OpenBuffer};
use crate::i18n::{tr, tr_args};
use crate::image_viewer::{
    IMAGE_MAX_SCALE, IMAGE_MIN_SCALE, IMAGE_SVG_SUPERSAMPLE, IMAGE_ZOOM_BUTTON_STEP,
    IMAGE_ZOOM_STEP, ImageAnimation, ImagePanDrag, ImageViewerMetrics, image_anchor_zoom,
    image_clamp_pan, image_fit_scale, image_frame_index, schedule_image_frame,
};
use crate::markdown::{self, BlockLineSpan, ImageBases, MAX_PREVIEW_BYTES};
use crate::pane_dock::{PaneDragSource, PaneHeaderControls};
use crate::prefs::{self, AutoSaveMode, Prefs};

const TCL_HIGHLIGHTS_QUERY: &str = r#"
(comment) @comment
(command name: (_) @function)
(variable_substitution) @variable
(escaped_character) @string.escape
(number) @number
(quoted_word) @string
[
  (if)
  (elseif)
  (else)
  (foreach)
  (while)
  (procedure)
  (set)
  (expr_cmd)
  (catch)
  (try)
  (finally)
  (namespace)
  (global)
] @keyword
"#;

pub(crate) fn register_extra_grammars() {
    let registry = LanguageRegistry::singleton();
    let dockerfile = GrammarConfig::new(
        "dockerfile",
        tree_sitter_containerfile::LANGUAGE.into(),
        Vec::new(),
        tree_sitter_containerfile::HIGHLIGHTS_QUERY,
        "",
        "",
    );
    registry.register("dockerfile", &dockerfile);
    registry.register("containerfile", &dockerfile);

    let tcl = GrammarConfig::new(
        "tcl",
        tree_sitter_tcl::LANGUAGE.into(),
        Vec::new(),
        TCL_HIGHLIGHTS_QUERY,
        "",
        "",
    );
    registry.register("tcl", &tcl);
    registry.register("tk", &tcl);
}

pub(crate) fn editor_language(path: &str, fallback: &str) -> String {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    if name == "dockerfile"
        || name.starts_with("dockerfile.")
        || name == "containerfile"
        || name.starts_with("containerfile.")
    {
        return "dockerfile".to_string();
    }
    match name.rsplit_once('.').map(|(_, extension)| extension) {
        Some("dockerfile" | "containerfile") => "dockerfile".to_string(),
        Some("tcl" | "tk") => "tcl".to_string(),
        Some(extension) => extension.to_string(),
        None => fallback.to_string(),
    }
}

const GUTTER_FONT_SCALE: f32 = 0.78;
const GUTTER_MIN_FONT_SIZE: f32 = 9.0;
const GUTTER_GAP: f32 = 4.0;

/// A point in the source document used to carry vertical position between the
/// code editor and the rendered Markdown preview.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SourceAnchor {
    /// Zero-based buffer/source line.
    line: usize,
    /// Fraction scrolled through that line, in `0.0..=1.0`.
    fraction: f64,
}

/// Convert a source anchor to a preview list offset.
///
/// The preview virtualizes top-level Markdown blocks, whose rendered heights
/// do not match source line heights. Mapping through the source block keeps
/// the same part of the document visible in both modes.
fn preview_scroll_anchor(blocks: &[BlockLineSpan], anchor: SourceAnchor) -> Option<(usize, f32)> {
    if blocks.is_empty() {
        return None;
    }
    let block_ix = blocks
        .iter()
        .position(|block| block.end_line >= anchor.line)
        .unwrap_or(blocks.len() - 1);
    let block = blocks[block_ix];
    let block_rows = block.end_line.saturating_sub(block.start_line).max(1) as f64;
    let line_in_block =
        anchor.line.saturating_sub(block.start_line) as f64 + anchor.fraction.clamp(0.0, 1.0);
    let fraction = (line_in_block / block_rows).clamp(0.0, 1.0);
    Some((block_ix, fraction as f32))
}

/// Convert a preview block index and in-block pixel fraction back to a source
/// anchor. The inverse lets preview scrolling resume the editor at the same
/// part of the document.
fn source_scroll_anchor(
    blocks: &[BlockLineSpan],
    block_ix: usize,
    block_fraction: f32,
) -> Option<SourceAnchor> {
    let block_ix = block_ix.min(blocks.len().checked_sub(1)?);
    let block = blocks[block_ix];
    let block_rows = block.end_line.saturating_sub(block.start_line) as f64;
    let position = block.start_line as f64 + f64::from(block_fraction.clamp(0.0, 1.0)) * block_rows;
    let line = position.floor() as usize;
    Some(SourceAnchor {
        line: line.min(block.end_line),
        fraction: (position - line as f64).clamp(0.0, 1.0),
    })
}

/// Keep line numbers visually subordinate to the code without giving up the
/// editor's one-column-per-digit alignment. The default six-pixel gap and body
/// font size make a five-digit gutter feel like a separate panel in large files.
pub(crate) fn code_editor_gutter_style(cx: &App) -> GutterStyle {
    GutterStyle::default()
        .with_gap(px(GUTTER_GAP))
        .with_line_number_font_size(px((f32::from(cx.theme().mono_font_size)
            * GUTTER_FONT_SCALE)
            .max(GUTTER_MIN_FONT_SIZE)))
        .with_line_number_color(cx.theme().muted_foreground.opacity(0.82))
        .with_active_line_number_color(cx.theme().muted_foreground)
}

/// Signals the shell that the buffer's saved/clean state changed. The dirty
/// flag drives the tab title, which the shell renders, so the pane must tell
/// its parent when it flips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    /// The dirty flag flipped.
    Changed,
    /// The file was written; Git views should refresh.
    Saved,
    /// The editor reloaded an external change from disk.
    Reloaded,
    /// A save finished without writing (conflict or I/O error); a close that
    /// was waiting for the write must be abandoned.
    SaveFailed,
}

/// What happened to a save request. A remote write finishes on a later frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved,
    Failed,
    Pending,
}

impl EventEmitter<EditorEvent> for EditorPane {}

pub struct EditorPane {
    /// Diff owns the toolbar but delegates saving, undo and conflicts here.
    in_diff: bool,
    path: SharedString,
    /// Path used to address the file through `backend`. Workspace editors use
    /// the same relative path as `path`; an external editor is rooted at the
    /// file's parent and addresses it by file name.
    backend_path: SharedString,
    title: SharedString,
    state: Entity<EditorState>,
    pane_focus: FocusHandle,
    backend: Backend,
    buffer: OpenBuffer,
    /// Cached [`OpenBuffer::is_dirty`] so the tab title does not walk the text
    /// every frame.
    dirty: bool,
    /// Binary, image or truncated content cannot be written back safely.
    read_only: bool,
    /// The file is a raster/SVG image: render it instead of text.
    image: bool,
    /// Non-image binary content: show a hint instead of an empty editor.
    binary: bool,
    /// Absolute path of the file on disk, used by the image element.
    abs_path: PathBuf,
    /// Interactive image state: `None` means fit, `Some` is an absolute scale.
    image_zoom: Option<f32>,
    image_pan: Point<Pixels>,
    image_metrics: Rc<Cell<ImageViewerMetrics>>,
    image_drag_origin: Option<(Point<Pixels>, Point<Pixels>)>,
    image_animation: Rc<RefCell<ImageAnimation>>,
    /// Directory relative image links in a Markdown preview resolve from.
    base_dir: Option<PathBuf>,
    /// The workspace root that bounds those image links.
    root: Option<PathBuf>,
    /// A `.md`/`.markdown` file can switch between editing and preview.
    markdown: bool,
    preview: bool,
    /// Retained rendered state so leaving and re-entering preview does not
    /// recreate its virtualized list from the top.
    preview_state: Option<Entity<TextViewState>>,
    /// Source last handed to [`Self::preview_state`], including image rewrites.
    synced_preview_source: Option<SharedString>,
    /// Prefetched local temp files for relative images in a remote Markdown
    /// document, keyed by the URL exactly as written in the source.
    remote_markdown_images: HashMap<String, PathBuf>,
    /// Remote image URLs currently being fetched, to avoid duplicate Server RPC
    /// requests when preview is toggled while the open-time prefetch runs.
    remote_markdown_fetching: HashSet<String>,
    /// Invalidates an in-flight prefetch after reload or rename.
    remote_markdown_generation: u64,
    /// Invalidates a deferred preview-scroll correction after another toggle.
    preview_scroll_generation: u64,
    /// Whether long lines wrap. The default is off so KIT exposes its native
    /// horizontal scrollbar and caret/selection auto-scroll.
    soft_wrap: bool,
    detail: SharedString,
    truncated: bool,
    /// The disk moved while the buffer was dirty; the user chooses Reload or
    /// Keep.
    external_dirty: bool,
    /// `stat` signature that raised [`Self::external_dirty`], so Keep can
    /// acknowledge exactly that version.
    external_signature: Option<(u64, u64)>,
    /// A version the user chose to keep editing against; re-detecting the same
    /// `stat` must not raise the banner again.
    acknowledged_disk: Option<(u64, u64)>,
    /// The last save hit a stale etag and offers Reload / Force.
    conflict: bool,
    error: Option<SharedString>,
    bytes: u64,
    /// A remote save is in flight; another request is ignored instead of
    /// racing the first one.
    saving: bool,
    /// Invalidates an older delayed autosave after the next edit.
    autosave_generation: u64,
    opened_at: Instant,
    first_paint_logged: bool,
    /// Drag handle supplied by the hosting Dock panel; `None` outside the Dock.
    pane_drag: Option<PaneDragSource>,
    /// Maximize/restore and close handles supplied by the hosting Dock panel.
    pane_controls: Option<PaneHeaderControls>,
    /// Whether the hosting pane is currently zoomed.
    pane_zoomed: bool,
    _state_sub: Subscription,
    _cursor_sub: Subscription,
    history: CursorHistory,
}

#[derive(Default)]
struct CursorHistory {
    back: Vec<usize>,
    forward: Vec<usize>,
    current: usize,
    last_move: Option<Instant>,
}

impl CursorHistory {
    fn record(&mut self, offset: usize, now: Instant) -> bool {
        if offset == self.current {
            return false;
        }
        let previous = std::mem::replace(&mut self.current, offset);
        let recent = self
            .last_move
            .replace(now)
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(500));
        if recent && previous.abs_diff(offset) <= 4 {
            return false;
        }
        self.forward.clear();
        if self.back.len() == 100 {
            self.back.remove(0);
        }
        self.back.push(previous);
        true
    }

    fn step(&mut self, forward: bool) -> Option<usize> {
        let (from, to) = if forward {
            (&mut self.forward, &mut self.back)
        } else {
            (&mut self.back, &mut self.forward)
        };
        let target = from.pop()?;
        to.push(self.current);
        self.current = target;
        self.last_move = None;
        Some(target)
    }
}

impl EditorPane {
    fn navigate_cursor(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.history.step(forward) else {
            return;
        };
        self.history.current = self.state.update(cx, |state, cx| {
            // The editor clips stale offsets to a valid UTF-8 boundary.
            state.set_selected_range(target..target, cx);
            state.focus(window, cx);
            state.cursor()
        });
        cx.notify();
    }

    pub(crate) fn new_diff(
        window: &mut Window,
        cx: &mut Context<Self>,
        content: &FileContent,
        backend: Backend,
    ) -> Self {
        let mut pane = Self::new(window, cx, content, backend);
        pane.in_diff = true;
        pane
    }

    pub(crate) fn diff_state(&self) -> Entity<EditorState> {
        self.state.clone()
    }

    pub(crate) fn diff_etag(&self) -> Option<&str> {
        self.buffer.etag.as_deref()
    }

    pub(crate) fn is_saving(&self) -> bool {
        self.saving
    }

    pub(crate) fn sync_diff_file(
        &mut self,
        content: FileContent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.dirty && !self.saving && self.buffer.etag.as_deref() != Some(content.etag.as_str())
        {
            self.apply_content(content, window, cx);
        }
    }

    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        content: &FileContent,
        backend: Backend,
    ) -> Self {
        Self::new_with_backend_path(window, cx, content, backend, content.path.clone())
    }

    /// Create an editor opened from an explicit path outside the workspace.
    pub(crate) fn new_external(
        window: &mut Window,
        cx: &mut Context<Self>,
        content: &FileContent,
        backend: Backend,
        backend_path: String,
    ) -> Self {
        Self::new_with_backend_path(window, cx, content, backend, backend_path)
    }

    fn new_with_backend_path(
        window: &mut Window,
        cx: &mut Context<Self>,
        content: &FileContent,
        backend: Backend,
        backend_path: String,
    ) -> Self {
        let name = content
            .path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&content.path)
            .to_string();
        let detail = describe(content);
        let language = editor_language(&content.path, &content.language);
        // A truncated read holds only the first TEXT_LIMIT bytes; saving it
        // back would destroy the rest of the file, so it is never writable.
        let read_only = content.binary || content.truncated;
        let markdown = matches!(
            content
                .path
                .rsplit_once('.')
                .map(|(_, extension)| extension.to_ascii_lowercase())
                .as_deref(),
            Some("md" | "markdown" | "mdx")
        );
        let base_dir = content.abs_path.parent().map(std::path::Path::to_path_buf);
        let text = content.text.clone();
        let state_language = language.clone();
        let state = {
            // Reborrow so the `move` closure does not consume the caller's
            // `&mut Window`; `cx.new` calls it synchronously.
            let window = &mut *window;
            cx.new(move |cx| {
                let mut state = EditorState::new(window, cx)
                    .default_value(text)
                    .language(state_language)
                    .soft_wrap(false);
                if read_only {
                    state.set_readonly(true, cx);
                }
                state
            })
        };
        let cursor_sub = cx.observe(&state, |this, state, cx| {
            if this.in_diff || this.image || this.binary {
                return;
            }
            let cursor = state.read(cx).cursor();
            if !cx.global::<Prefs>().cursor_navigation {
                this.history = CursorHistory {
                    current: cursor,
                    ..Default::default()
                };
            } else if this.history.record(cursor, Instant::now()) {
                cx.notify();
            }
        });
        let state_sub = cx.subscribe_in(
            &state,
            window,
            |this, _state, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.refresh_dirty(cx);
                    this.schedule_autosave(window, cx);
                }
                InputEvent::Blur => {
                    if matches!(cx.global::<Prefs>().auto_save, AutoSaveMode::OnFocusChange) {
                        this.autosave_if_needed(window, cx);
                    }
                }
                _ => {}
            },
        );
        Self {
            in_diff: false,
            path: content.path.clone().into(),
            backend_path: backend_path.into(),
            title: name.into(),
            state,
            pane_focus: cx.focus_handle(),
            backend,
            buffer: OpenBuffer::from_content(content),
            dirty: false,
            read_only,
            image: content.image,
            binary: content.binary && !content.image,
            abs_path: content.abs_path.clone(),
            image_zoom: None,
            image_pan: Point::default(),
            image_metrics: Rc::new(Cell::new(ImageViewerMetrics::default())),
            image_drag_origin: None,
            image_animation: Rc::new(RefCell::new(ImageAnimation::default())),
            base_dir,
            root: content.root.clone(),
            markdown,
            preview: false,
            preview_state: None,
            synced_preview_source: None,
            remote_markdown_images: HashMap::new(),
            remote_markdown_fetching: HashSet::new(),
            remote_markdown_generation: 0,
            preview_scroll_generation: 0,
            soft_wrap: false,
            detail: detail.into(),
            truncated: content.truncated,
            external_dirty: false,
            external_signature: None,
            acknowledged_disk: None,
            conflict: false,
            error: None,
            bytes: content.size,
            saving: false,
            autosave_generation: 0,
            opened_at: Instant::now(),
            first_paint_logged: false,
            pane_drag: None,
            pane_controls: None,
            pane_zoomed: false,
            _state_sub: state_sub,
            _cursor_sub: cursor_sub,
            history: CursorHistory::default(),
        }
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

    pub fn path(&self) -> &SharedString {
        &self.path
    }

    /// Reconnect the transport without touching the buffer, saved etag or undo stack.
    pub(crate) fn reconnect_backend(&mut self, backend: Backend, cx: &mut Context<Self>) {
        if !self.backend.client().is_closed() {
            return;
        }
        if !self.is_external() {
            self.backend = backend;
            return;
        }
        let path = self.path.to_string();
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let _ = tx
                .send(Backend::file_parent(backend.client(), &path).await)
                .await;
        });
        cx.spawn(async move |this, cx| match rx.recv().await {
            Ok(Ok((fs, name))) => {
                let _ = this.update(cx, |editor, cx| {
                    if editor.backend.client().is_closed() && !fs.client().is_closed() {
                        editor.backend = fs;
                        editor.backend_path = name.into();
                        cx.notify();
                    }
                });
            }
            Ok(Err(error)) => log::warn!("reopening editor directory: {error}"),
            Err(_) => {}
        })
        .detach();
    }

    pub(crate) fn is_external(&self) -> bool {
        self.path != self.backend_path
    }

    /// Follow a rename of the file or one of its parent directories.
    ///
    /// The buffer, its saved baseline and its etag move with the entry, so a
    /// dirty tab keeps its text and becomes savable at the new path. Returns
    /// whether this editor was affected.
    pub(crate) fn retarget(&mut self, from: &str, to: &str, cx: &mut Context<Self>) -> bool {
        let path = self.path.to_string();
        let new_path = if path == from {
            to.to_string()
        } else if let Some(rest) = path
            .strip_prefix(from)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            format!("{to}/{rest}")
        } else {
            return false;
        };
        if new_path == path {
            return false;
        }
        self.title = new_path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&new_path)
            .to_string()
            .into();
        self.markdown = matches!(
            new_path
                .rsplit_once('.')
                .map(|(_, extension)| extension.to_ascii_lowercase())
                .as_deref(),
            Some("md" | "markdown" | "mdx")
        );
        if !self.markdown {
            self.preview = false;
            self.preview_state = None;
            self.synced_preview_source = None;
            self.preview_scroll_generation = self.preview_scroll_generation.wrapping_add(1);
        }
        self.path = new_path.clone().into();
        self.backend_path = new_path.clone().into();
        if let Some(root) = &self.root {
            // `root` only exists for a local workspace; a remote editor keeps
            // its display-only absolute path untouched.
            let abs_path = root.join(&new_path);
            self.base_dir = abs_path.parent().map(std::path::Path::to_path_buf);
            self.abs_path = abs_path;
        }
        if self.markdown {
            self.reset_remote_markdown_images(cx);
        }
        cx.notify();
        true
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub(crate) fn command_target(&self) -> Option<crate::quick_commands::Target> {
        (!self.preview && !self.image && !self.read_only).then(|| {
            crate::quick_commands::Target::new(&self.state, |state| state.is_editable())
        })
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if self.preview {
            self.pane_focus.focus(window, cx);
        } else {
            self.state.update(cx, |state, cx| state.focus(window, cx));
        }
    }

    /// Reveal the precise occurrence even if this tab was previewing Markdown.
    pub(crate) fn go_to_match(&mut self, location: &SearchLocation, cx: &mut Context<Self>) {
        if self.image || self.binary || location.line == 0 {
            return;
        }
        if self.preview {
            self.preview_scroll_generation = self.preview_scroll_generation.wrapping_add(1);
            self.preview = false;
        }
        let range = search_selection(self.state.read(cx).text(), location);
        self.state
            .update(cx, |state, cx| state.set_selected_range(range, cx));
        cx.notify();
    }

    fn reset_remote_markdown_images(&mut self, cx: &mut Context<Self>) {
        self.remote_markdown_images.clear();
        self.remote_markdown_fetching.clear();
        self.remote_markdown_generation = self.remote_markdown_generation.wrapping_add(1);
        if self.markdown {
            self.prefetch_remote_markdown_images(cx);
        }
    }

    /// Start caching relative images for a remote Markdown document.
    ///
    /// The open path calls this immediately so the resources are usually ready
    /// before the first preview. Entering preview calls it again to pick up
    /// links added to the buffer without re-fetching images that are already
    /// cached or in flight.
    pub(crate) fn prefetch_remote_markdown_images(&mut self, cx: &mut Context<Self>) {
        if !self.markdown {
            return;
        }
        let text = self.state.read(cx).text().to_string();
        if text.len() > MAX_PREVIEW_BYTES {
            return;
        }
        let targets = markdown::remote_image_targets(&self.backend_path, &text);
        let current: HashSet<&str> = targets.iter().map(|target| target.url.as_str()).collect();
        self.remote_markdown_images
            .retain(|url, _| current.contains(url.as_str()));
        let missing: Vec<_> = targets
            .into_iter()
            .filter(|target| {
                !self.remote_markdown_images.contains_key(&target.url)
                    && !self.remote_markdown_fetching.contains(&target.url)
            })
            .collect();
        if missing.is_empty() {
            return;
        }
        for target in &missing {
            self.remote_markdown_fetching.insert(target.url.clone());
        }

        let generation = self.remote_markdown_generation;
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            for target in missing {
                if !this
                    .update(cx, |this, _| this.remote_markdown_generation == generation)
                    .unwrap_or(false)
                {
                    return;
                }

                let result = backend.read_bytes(&target.path).resolve().await;
                let cached = match result {
                    Ok(image) if image.bytes.len() as u64 <= markdown::MAX_PREVIEW_IMAGE_BYTES => {
                        match crate::image_cache::write_remote(
                            &target.path,
                            &image.etag,
                            &image.bytes,
                        ) {
                            Ok(path) => Some(path),
                            Err(error) => {
                                log::warn!(
                                    "1.0 remote Markdown image {} cache failed: {error}",
                                    target.path
                                );
                                None
                            }
                        }
                    }
                    Ok(_) => {
                        log::warn!(
                            "1.0 remote Markdown image {} exceeds the preview limit",
                            target.path
                        );
                        None
                    }
                    Err(error) => {
                        log::warn!(
                            "1.0 remote Markdown image {} read failed: {error}",
                            target.path
                        );
                        None
                    }
                };

                let url = target.url;
                let _ = this.update(cx, |this, cx| {
                    if this.remote_markdown_generation != generation {
                        return;
                    }
                    this.remote_markdown_fetching.remove(&url);
                    if let Some(path) = cached {
                        this.remote_markdown_images.insert(url, path);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Toggle the rendered Markdown view. Files without Markdown handling
    /// leave the shortcut untouched.
    pub(crate) fn toggle_markdown_preview(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.markdown || self.in_diff {
            return false;
        }
        self.preview_scroll_generation = self.preview_scroll_generation.wrapping_add(1);
        if self.preview {
            if self.state.read(cx).text().len() <= MAX_PREVIEW_BYTES {
                if let Some(anchor) = self.source_anchor_from_preview(cx) {
                    self.scroll_editor_to_source_anchor(anchor, cx);
                }
            }
            self.preview = false;
            self.focus(window, cx);
            cx.notify();
            return true;
        }

        let editor_anchor = self.editor_source_anchor(cx);
        let generation = self.preview_scroll_generation;
        self.prefetch_remote_markdown_images(cx);
        let mut preview_target = None;
        if self.state.read(cx).text().len() <= MAX_PREVIEW_BYTES {
            let (source, preview_state) = self.sync_preview_state(cx);
            let blocks = markdown::block_line_spans(&source);
            if let Some(anchor) = editor_anchor
                && let Some((block_ix, block_fraction)) = preview_scroll_anchor(&blocks, anchor)
            {
                // Make the target visible in the first preview frame, then
                // align its block at the top after the list has measured it.
                self.reveal_preview_block(&preview_state, &source, &blocks, block_ix, cx);
                preview_target = Some((preview_state, block_ix, block_fraction));
            }
        }
        self.preview = true;
        if let Some((preview_state, block_ix, block_fraction)) = preview_target {
            cx.on_next_frame(window, move |this, window, cx| {
                this.finish_preview_scroll(
                    &preview_state,
                    generation,
                    block_ix,
                    block_fraction,
                    0,
                    window,
                    cx,
                );
            });
        }
        self.focus(window, cx);
        cx.notify();
        true
    }

    fn ensure_preview_state(&mut self, cx: &mut Context<Self>) -> Entity<TextViewState> {
        if let Some(state) = &self.preview_state {
            return state.clone();
        }
        let state = cx.new(|cx| TextViewState::markdown("", cx));
        self.preview_state = Some(state.clone());
        state
    }

    fn rewritten_preview_source(&self, cx: &App) -> String {
        let text = self.state.read(cx).text().to_string();
        markdown::rewrite_images(
            &text,
            ImageBases {
                base_dir: self.base_dir.as_deref(),
                root: self.root.as_deref(),
                remote_images: Some(&self.remote_markdown_images),
            },
        )
        .0
    }

    fn sync_preview_state(&mut self, cx: &mut Context<Self>) -> (String, Entity<TextViewState>) {
        let source = self.rewritten_preview_source(cx);
        let state = self.ensure_preview_state(cx);
        if self.synced_preview_source.as_deref() != Some(source.as_str()) {
            let text = SharedString::from(source.clone());
            state.update(cx, |state, cx| state.set_text(&text, cx));
            self.synced_preview_source = Some(text);
        }
        (source, state)
    }

    fn editor_source_anchor(&self, cx: &App) -> Option<SourceAnchor> {
        let state = self.state.read(cx);
        let line_height = f64::from(f32::from(state.line_height()?));
        if line_height <= 0.0 {
            return None;
        }
        let row_position = (-state.scroll_y_f64() / line_height).max(0.0);
        let last_row = state.display_map().display_row_count().saturating_sub(1);
        let row = (row_position.floor() as usize).min(last_row);
        Some(SourceAnchor {
            line: state.display_map().display_row_to_buffer_line(row),
            fraction: (row_position - row as f64).clamp(0.0, 1.0),
        })
    }

    fn source_anchor_from_preview(&self, cx: &App) -> Option<SourceAnchor> {
        let state = self.preview_state.as_ref()?.read(cx);
        let rendered = state.rendered_text();
        let blocks = markdown::block_line_spans(rendered.source());
        if blocks.is_empty() {
            return None;
        }
        let list = state.list_state();
        let top = list.logical_scroll_top();
        let fraction = if top.item_ix >= blocks.len() {
            1.0
        } else {
            list.bounds_for_item(top.item_ix)
                .map(|bounds| {
                    let height = f32::from(bounds.size.height);
                    if height > 0.0 {
                        (f32::from(top.offset_in_item) / height).clamp(0.0, 1.0)
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0)
        };
        source_scroll_anchor(&blocks, top.item_ix, fraction)
    }

    fn scroll_editor_to_source_anchor(&mut self, anchor: SourceAnchor, cx: &mut Context<Self>) {
        let target_y = {
            let state = self.state.read(cx);
            let Some(line_height) = state.line_height() else {
                return;
            };
            let last_line = state.text().lines_len().saturating_sub(1);
            let line = anchor.line.min(last_line);
            let display_row = state.display_map().buffer_line_to_display_row(line);
            -((display_row as f64 + anchor.fraction.clamp(0.0, 1.0))
                * f64::from(f32::from(line_height)))
        };
        self.state.update(cx, |state, cx| {
            state.set_scroll_y_f64(target_y, cx);
        });
    }

    fn reveal_preview_block(
        &self,
        preview_state: &Entity<TextViewState>,
        source: &str,
        blocks: &[BlockLineSpan],
        block_ix: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(block) = blocks.get(block_ix).copied() else {
            return;
        };
        let source_range = markdown::block_byte_range(source, block);
        if source_range.is_empty() {
            return;
        }
        preview_state.update(cx, |state, cx| {
            let rendered = state.rendered_text();
            if let Some(range) = rendered.range_for_source(source_range) {
                let _ = state.reveal_range(range, cx);
            }
        });
    }

    fn finish_preview_scroll(
        &mut self,
        preview_state: &Entity<TextViewState>,
        generation: u64,
        block_ix: usize,
        block_fraction: f32,
        attempt: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.preview || self.preview_scroll_generation != generation {
            return;
        }
        let (item_count, bounds) = {
            let state = preview_state.read(cx);
            let list = state.list_state();
            (list.item_count(), list.bounds_for_item(block_ix))
        };
        if item_count == 0 || (bounds.is_none() && attempt < 8) {
            let preview_state = preview_state.clone();
            cx.on_next_frame(window, move |this, window, cx| {
                this.finish_preview_scroll(
                    &preview_state,
                    generation,
                    block_ix,
                    block_fraction,
                    attempt.saturating_add(1),
                    window,
                    cx,
                );
            });
            return;
        }
        if item_count == 0 {
            return;
        }
        let item_ix = block_ix.min(item_count - 1);
        let offset_in_item = if item_ix == block_ix {
            bounds
                .map(|bounds| bounds.size.height * block_fraction.clamp(0.0, 1.0))
                .unwrap_or(px(0.0))
        } else {
            px(0.0)
        };
        preview_state.update(cx, |state, _| {
            state.list_state().scroll_to(ListOffset {
                item_ix,
                offset_in_item,
            });
        });
        cx.notify();
    }

    fn refresh_dirty(&mut self, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        let text = state.text();
        let dirty = self.buffer.differs(text.len(), text.chars());
        if dirty != self.dirty {
            self.dirty = dirty;
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    fn schedule_autosave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dirty
            || self.read_only
            || self.saving
            || self.conflict
            || !matches!(cx.global::<Prefs>().auto_save, AutoSaveMode::AfterDelay)
        {
            return;
        }
        self.autosave_generation = self.autosave_generation.wrapping_add(1);
        let generation = self.autosave_generation;
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(prefs::AUTO_SAVE_DELAY_MS))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.autosave_generation == generation
                    && matches!(cx.global::<Prefs>().auto_save, AutoSaveMode::AfterDelay)
                {
                    this.autosave_if_needed(window, cx);
                }
            });
        })
        .detach();
    }

    /// Write this buffer when it is dirty and safe to save. Focus and window
    /// autosave modes call this directly; delayed autosave uses it from its
    /// debounce timer.
    pub(crate) fn autosave_if_needed(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.dirty || self.read_only || self.saving || self.conflict {
            return false;
        }
        !matches!(self.save(window, cx, false), SaveOutcome::Failed)
    }

    /// Write the buffer back. `force` skips the etag precondition after the
    /// user picked Force on a conflict. Returns whether the file was written.
    pub fn save(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        force: bool,
    ) -> SaveOutcome {
        if self.read_only || (self.in_diff && !self.dirty && !force) {
            return SaveOutcome::Saved;
        }
        // A remote write is already in flight; do not let a second dialog or
        // a Ctrl+S race it.
        if self.saving {
            return SaveOutcome::Pending;
        }
        let text = self.state.read(cx).text().to_string();
        let encoding = self.buffer.encoding;
        let eol = self.buffer.eol;
        let expected = self.buffer.etag.clone();
        let reply = self.backend.write_file_encoded(
            &self.backend_path,
            &text,
            encoding,
            eol,
            expected.as_deref(),
            force,
        );
        match reply {
            crate::backend::FsReply::Ready(result) => self.finish_save(result, &text, cx),
            crate::backend::FsReply::Pending(receiver) => {
                self.saving = true;
                let window = window.window_handle();
                cx.spawn(async move |this, cx| {
                    let result = receiver
                        .recv()
                        .await
                        .unwrap_or_else(|_| Err(FsError::Io(tr("保存结束但没有结果").to_string())));
                    let reschedule = this
                        .update(cx, |this, cx| {
                            this.finish_save(result, &text, cx) == SaveOutcome::Saved && this.dirty
                        })
                        .unwrap_or(false);
                    if reschedule {
                        let _ = window.update(cx, |_, window, cx| {
                            let _ = this.update(cx, |this, cx| this.schedule_autosave(window, cx));
                        });
                    }
                })
                .detach();
                SaveOutcome::Pending
            }
        }
    }

    fn finish_save(
        &mut self,
        result: Result<WriteResult, FsError>,
        sent: &str,
        cx: &mut Context<Self>,
    ) -> SaveOutcome {
        self.saving = false;
        match result {
            Ok(written) => {
                // A remote save can finish after another keystroke. Only the
                // submitted snapshot belongs to the new disk version.
                self.buffer.adopt_saved(sent, &written);
                let text = self.state.read(cx).text();
                self.dirty = self.buffer.differs(text.len(), text.chars());
                self.conflict = false;
                self.external_dirty = false;
                self.external_signature = None;
                self.acknowledged_disk = None;
                self.error = None;
                cx.emit(EditorEvent::Saved);
                cx.notify();
                SaveOutcome::Saved
            }
            Err(FsError::Conflict { .. }) => {
                self.conflict = true;
                cx.emit(EditorEvent::SaveFailed);
                cx.notify();
                SaveOutcome::Failed
            }
            Err(error) => {
                self.error =
                    Some(tr_args("保存失败：{error}", &[("error", error.to_string())]).into());
                cx.emit(EditorEvent::SaveFailed);
                cx.notify();
                SaveOutcome::Failed
            }
        }
    }

    /// Replace the buffer with the file on disk, discarding unsaved edits.
    /// A failed read keeps the buffer and reports the error instead.
    pub fn reload_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reply = self.backend.read_file(&self.backend_path);
        match reply {
            crate::backend::FsReply::Ready(result) => {
                self.apply_read(result, window, cx);
            }
            crate::backend::FsReply::Pending(receiver) => {
                // A remote read may outlive a keystroke or another save.
                // Keep a cheap rope snapshot to avoid replacing newer input.
                let original = self.state.read(cx).text().clone();
                let etag = self.buffer.etag.clone();
                cx.spawn_in(window, async move |this, cx| {
                    let result = receiver
                        .recv()
                        .await
                        .unwrap_or_else(|_| Err(FsError::Io(tr("读取结束但没有结果").to_string())));
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.buffer.etag == etag && this.state.read(cx).text() == &original {
                            this.apply_read(result, window, cx);
                        }
                    });
                })
                .detach();
            }
        }
    }

    fn apply_read(
        &mut self,
        result: Result<FileContent, FsError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            // A file that turned binary cannot be represented as text; keep
            // the buffer instead of replacing it with an empty one.
            Ok(content) if content.binary => {
                self.error = Some(tr("重新加载失败：文件现在是二进制").into());
                cx.notify();
            }
            Ok(content) => {
                self.apply_content(content, window, cx);
                cx.emit(EditorEvent::Reloaded);
            }
            Err(error) => {
                self.error =
                    Some(tr_args("重新加载失败：{error}", &[("error", error.to_string())]).into());
                cx.notify();
            }
        }
    }

    fn apply_content(&mut self, content: FileContent, window: &mut Window, cx: &mut Context<Self>) {
        let cursor = self.state.read(cx).cursor();
        let text = content.text.clone();
        let cursor = clamp_char_boundary(&text, cursor);
        // A file that grew past TEXT_LIMIT was only partially read; it must
        // become read-only here too, or a save would truncate it on disk.
        let read_only = content.binary || content.truncated;
        self.state.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.set_selected_range(cursor..cursor, cx);
            state.set_readonly(read_only, cx);
        });
        let was_dirty = self.dirty;
        self.buffer.adopt_reloaded(&content);
        self.detail = describe(&content).into();
        self.read_only = read_only;
        self.truncated = content.truncated;
        self.dirty = false;
        self.conflict = false;
        self.external_dirty = false;
        self.external_signature = None;
        self.acknowledged_disk = None;
        self.error = None;
        if self.markdown {
            self.reset_remote_markdown_images(cx);
        }
        if was_dirty {
            cx.emit(EditorEvent::Changed);
        }
        cx.notify();
    }

    /// `stat` the file and react to an external change. Called when the tab
    /// gains focus or the window becomes active, not on a timer.
    pub fn check_external(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        let reply = self.backend.stat(&self.backend_path);
        match reply {
            crate::backend::FsReply::Ready(Ok(entry)) => self.apply_stat(entry, window, cx),
            crate::backend::FsReply::Ready(Err(_)) => {
                // Missing during a save's rename window is not an orphan
                // signal this phase acts on; leave the buffer alone.
            }
            crate::backend::FsReply::Pending(receiver) => {
                cx.spawn_in(window, async move |this, cx| {
                    if let Ok(Ok(entry)) = receiver.recv().await {
                        let _ = this.update_in(cx, |this, window, cx| {
                            this.apply_stat(entry, window, cx);
                        });
                    }
                })
                .detach();
            }
        }
    }

    fn apply_stat(&mut self, entry: cob_fs::Entry, window: &mut Window, cx: &mut Context<Self>) {
        let mtime = entry.mtime.unwrap_or(0);
        let size = entry.size.unwrap_or(0);
        match self.buffer.disk_verdict(mtime, size, self.dirty) {
            DiskVerdict::Unchanged => {}
            DiskVerdict::Reload => self.reload_from_disk(window, cx),
            DiskVerdict::DirtyConflict => {
                if self.acknowledged_disk == Some((mtime, size)) || self.external_dirty {
                    return;
                }
                self.external_dirty = true;
                self.external_signature = Some((mtime, size));
                cx.notify();
            }
        }
    }

    fn keep_external_edits(&mut self, cx: &mut Context<Self>) {
        self.acknowledged_disk = self.external_signature.take();
        self.external_dirty = false;
        cx.notify();
    }
}

fn describe(content: &FileContent) -> String {
    if content.image {
        tr_args("图片 · {size}", &[("size", human_size(content.size))])
    } else if content.binary {
        tr_args("二进制文件 · {size}", &[("size", human_size(content.size))])
    } else {
        tr_args(
            "{language} · {lines} 行 · {encoding} · {eol}",
            &[
                ("language", content.language.clone()),
                ("lines", content.line_count.to_string()),
                ("encoding", content.encoding.label().to_string()),
                ("eol", eol_label(content.eol).to_string()),
            ],
        )
    }
}

/// Offsets refer to the saved buffer. Never select unrelated text or split a
/// UTF-8 character if an unsaved edit or an external writer shifted the hit.
fn search_selection(text: &Rope, location: &SearchLocation) -> std::ops::Range<usize> {
    let start = line_start_offset(text, location.line);
    let fallback = start..start;
    let row = location.line.saturating_sub(1);
    if row >= text.lines_len() || location.range.start < start || location.range.end < start {
        return fallback;
    }
    let line = text.slice_line(row).to_string();
    let relative = location.range.start - start..location.range.end - start;
    match line.get(relative) {
        Some(matched) if matched.starts_with(&location.matched) => location.range.clone(),
        _ => fallback,
    }
}

/// Byte offset at the start of a one-based line. A stale search result that
/// points past the new end of the file lands at the end of the buffer.
fn line_start_offset(text: &Rope, line: usize) -> usize {
    text.line_start_offset(line.saturating_sub(1))
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn eol_label(eol: cob_fs::LineEnding) -> &'static str {
    match eol {
        cob_fs::LineEnding::Lf => "LF",
        cob_fs::LineEnding::Crlf => "CRLF",
        cob_fs::LineEnding::Cr => "CR",
    }
}

fn clamp_char_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Map gpui-kit's theme tokens onto the preview's rich-text roles.
fn preview_style(theme: &Theme) -> TextViewStyle {
    TextViewStyle::default()
        .with_foreground(theme.foreground)
        .with_muted_foreground(theme.muted_foreground)
        .with_link(theme.primary)
        .with_selection(theme.selection)
        .with_code_background(theme.accent)
        // `default()` carries the light palette's explicit inline-code
        // background. Override it with the active theme instead of relying on
        // the code-block fallback.
        .with_inline_code(HighlightStyle {
            background_color: Some(theme.accent),
            ..Default::default()
        })
        .with_border(theme.border)
        .with_dark(theme.is_dark())
}

impl EditorPane {
    /// The rendered Markdown body. The source is the live editor buffer, so a
    /// preview reflects unsaved edits; images are rewritten here (not by
    /// `TextView`) so remote URLs never turn into a network request.
    fn markdown_preview(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let text = self.state.read(cx).text().to_string();
        if text.len() > MAX_PREVIEW_BYTES {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(Label::new(tr("文件过大，已跳过预览")).text_sm())
                .child(
                    Label::new(tr_args(
                        "预览上限为 {limit} KiB",
                        &[("limit", (MAX_PREVIEW_BYTES / 1024).to_string())],
                    ))
                    .text_xs()
                    .text_color(cx.theme().muted_foreground),
                )
                .into_any_element();
        }
        let (source, images) = markdown::rewrite_images(
            &text,
            ImageBases {
                base_dir: self.base_dir.as_deref(),
                root: self.root.as_deref(),
                remote_images: Some(&self.remote_markdown_images),
            },
        );
        let preview_state = self.ensure_preview_state(cx);
        if self.synced_preview_source.as_deref() != Some(source.as_str()) {
            let text = SharedString::from(source.clone());
            preview_state.update(cx, |state, cx| state.set_text(&text, cx));
            self.synced_preview_source = Some(text);
        }
        TextView::new(&preview_state)
            .style(preview_style(cx.theme()))
            .image_source(markdown::resolver(Arc::new(images)))
            .selectable(true)
            .scrollable(true)
            .text_sm()
            .p_4()
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .into_any_element()
    }

    fn toggle_soft_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.soft_wrap = !self.soft_wrap;
        let soft_wrap = self.soft_wrap;
        self.state.update(cx, |state, cx| {
            state.set_soft_wrap(soft_wrap, window, cx);
        });
        cx.notify();
    }

    /// Image controls use gpui-kit's button variants and theme tokens. Only the
    /// bitmap is custom-painted; every chrome colour follows the active KIT
    /// theme and updates when the global theme changes.
    fn image_zoom_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let label = match self.image_zoom {
            Some(zoom) => format!("{:.0}%", zoom * 100.0),
            None => tr("适应窗口"),
        };
        let out_metrics = self.image_metrics.clone();
        let in_metrics = self.image_metrics.clone();
        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .child(
                Button::new("v1-image-zoom-out")
                    .ghost()
                    .xsmall()
                    .tooltip(tr("缩小图片"))
                    .label("−")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.image_zoom_by(1.0 / IMAGE_ZOOM_BUTTON_STEP, &out_metrics, cx);
                    })),
            )
            .child(
                Label::new(label)
                    .text_xs()
                    .text_color(theme.muted_foreground),
            )
            .child(
                Button::new("v1-image-zoom-in")
                    .ghost()
                    .xsmall()
                    .tooltip(tr("放大图片"))
                    .label("+")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.image_zoom_by(IMAGE_ZOOM_BUTTON_STEP, &in_metrics, cx);
                    })),
            )
            .child(
                Button::new("v1-image-actual-size")
                    .ghost()
                    .xsmall()
                    .tooltip(tr("图片实际大小"))
                    .label("1:1")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.image_set_zoom(Some(1.0), cx);
                    })),
            )
            .child(
                Button::new("v1-image-fit")
                    .ghost()
                    .xsmall()
                    .tooltip(tr("图片适应窗口"))
                    .label(tr("适应窗口"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.image_set_zoom(None, cx);
                    })),
            )
            .into_any_element()
    }

    /// Paint the bitmap through a canvas so it can be fitted, cursor-anchored
    /// zoomed and panned. The surrounding element uses the active KIT theme.
    fn image_viewer(&self, cx: &mut Context<Self>) -> AnyElement {
        let path = self.abs_path.clone();
        let source_path = self.path.to_string();
        let source_path_paint = source_path;
        let is_svg = path
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"));
        schedule_image_frame(&self.image_animation, &self.path, cx);
        let zoom = self.image_zoom;
        let pan = (f32::from(self.image_pan.x), f32::from(self.image_pan.y));
        let metrics_prepaint = self.image_metrics.clone();
        let metrics_paint = self.image_metrics.clone();
        let metrics_wheel = self.image_metrics.clone();
        let metrics_drag = self.image_metrics.clone();
        let animation = self.image_animation.clone();

        let image_canvas = canvas(
            move |bounds, window, cx| {
                let resource = Resource::from(path.clone());
                let data = window.use_asset::<ImgResourceLoader>(&resource, cx);
                if let Some(Ok(data)) = &data
                    && data.frame_count() > 0
                {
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
                let frame = image_frame_index(&animation, &source_path_paint, &data, window);
                let image_bounds = Bounds::new(
                    Point { x: px(x), y: px(y) },
                    Size::new(px(width), px(height)),
                );
                let _ = window.paint_image(
                    image_bounds,
                    image_bounds,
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

        let theme = cx.theme();
        div()
            .id("v1-image-viewer")
            .relative()
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .overflow_hidden()
            .bg(theme.background)
            .cursor(if self.image_drag_origin.is_some() {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .on_scroll(cx.listener(move |this, event, _, cx| {
                this.image_on_wheel(event, &metrics_wheel, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.pane_focus.focus(window, cx);
                    if event.click_count >= 2 {
                        this.image_set_zoom(None, cx);
                        this.image_drag_origin = None;
                    } else {
                        this.image_drag_origin = Some((event.position, this.image_pan));
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.image_drag_origin.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.image_drag_origin.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_drag(ImagePanDrag, |_, _, _, cx| {
                cx.new(|_| crate::image_viewer::ImagePanGhost)
            })
            .on_drag_move::<ImagePanDrag>(cx.listener(
                move |this, event: &DragMoveEvent<ImagePanDrag>, _, cx| {
                    this.image_on_drag(event.event.position, &metrics_drag, cx);
                },
            ))
            .child(image_canvas)
            .into_any_element()
    }

    /// Ctrl+wheel zooms around the pointer; a plain wheel pans a zoomed image.
    fn image_on_wheel(
        &mut self,
        event: &ScrollEvent,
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
        let current_scale = self.image_zoom.unwrap_or(metrics.scale);
        let content = (
            metrics.natural_width * current_scale,
            metrics.natural_height * current_scale,
        );
        let base_pan = image_clamp_pan(
            (f32::from(self.image_pan.x), f32::from(self.image_pan.y)),
            content,
            viewport,
        );
        let (delta_x, delta_y) = match event.delta {
            ScrollDelta::Lines(delta) => (delta.x * 20.0, delta.y * 20.0),
            ScrollDelta::Pixels(delta) => (f32::from(delta.x), f32::from(delta.y)),
        };
        if event.modifiers.control {
            if delta_y == 0.0 {
                return;
            }
            let notches = match event.delta {
                ScrollDelta::Lines(delta) => delta.y / 3.0,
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
            self.image_zoom = Some(target);
            self.image_pan = Point {
                x: px(pan_x),
                y: px(pan_y),
            };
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
            self.image_pan = Point {
                x: px(pan_x),
                y: px(pan_y),
            };
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn image_on_drag(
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
        let scale = self.image_zoom.unwrap_or(metrics.scale);
        let content = (
            metrics.natural_width * scale,
            metrics.natural_height * scale,
        );
        let (pan_x, pan_y) = image_clamp_pan(
            (f32::from(start_pan.x) + dx, f32::from(start_pan.y) + dy),
            content,
            (metrics.width, metrics.height),
        );
        self.image_pan = Point {
            x: px(pan_x),
            y: px(pan_y),
        };
        cx.notify();
    }

    fn image_zoom_by(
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
        let current = self.image_zoom.unwrap_or(metrics.scale);
        let target = (current * factor).clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE);
        if (target - current).abs() < 0.0001 {
            return;
        }
        let viewport = (metrics.width, metrics.height);
        let visible_content = (
            metrics.natural_width * current,
            metrics.natural_height * current,
        );
        let base_pan = image_clamp_pan(
            (f32::from(self.image_pan.x), f32::from(self.image_pan.y)),
            visible_content,
            viewport,
        );
        let content = (
            metrics.natural_width * target,
            metrics.natural_height * target,
        );
        let (pan_x, pan_y) = image_clamp_pan(
            image_anchor_zoom((0.0, 0.0), base_pan, current, target),
            content,
            viewport,
        );
        self.image_zoom = Some(target);
        self.image_pan = Point {
            x: px(pan_x),
            y: px(pan_y),
        };
        cx.notify();
    }

    fn image_set_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
        self.image_zoom = zoom.map(|zoom| zoom.clamp(IMAGE_MIN_SCALE, IMAGE_MAX_SCALE));
        self.image_pan = Point::default();
        cx.notify();
    }
}

impl Render for EditorPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.first_paint_logged {
            self.first_paint_logged = true;
            // Evidence for the P1 large-file first-frame check. The KIT
            // tree-sitter highlighter uses a small synchronous budget and
            // completes oversized parses in the background.
            log::info!(
                "1.0 editor: first paint of {} ({} B) after {} ms",
                self.path,
                self.bytes,
                self.opened_at.elapsed().as_millis()
            );
        }
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        let warning = cx.theme().warning;
        let danger = cx.theme().danger;
        let banner_bg = cx.theme().sidebar;
        let truncated = self.truncated;
        let read_only = self.read_only;
        let dirty = self.dirty;
        let external_dirty = self.external_dirty;
        let conflict = self.conflict;
        let error = self.error.clone();
        let compact =
            window.viewport_size().width < px(1120.0) || cx.global::<Prefs>().ui_font_size > 17.0;
        let image_controls = self.image.then(|| self.image_zoom_controls(cx));
        let wrap_control = (!self.image && !self.binary).then(|| {
            Button::new("v1-editor-soft-wrap")
                .ghost()
                .xsmall()
                .selected(self.soft_wrap)
                .toggled(self.soft_wrap)
                .tooltip(tr("自动换行（关闭时支持横向滚动）"))
                .accessibility_label(tr("换行"))
                .map(|button| {
                    if compact {
                        button.icon(IconName::TextWrap)
                    } else {
                        button.label(tr("换行"))
                    }
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_soft_wrap(window, cx);
                }))
        });

        let state_label = if read_only {
            Some(tr("只读"))
        } else if dirty {
            Some(tr("已修改"))
        } else {
            None
        };
        let (zoom_control, close_control) = match self.pane_controls.as_ref() {
            Some(controls) => (
                Some(controls.zoom_button("editor-pane-zoom", self.pane_zoomed, cx)),
                Some(controls.close_button("editor-pane-close", cx)),
            ),
            None => (None, None),
        };

        let key_context = if self.markdown {
            "MarkdownEditor"
        } else {
            "EditorPane"
        };
        let entity_id = cx.entity().entity_id();
        let path_control = crate::ui::copy_path::copy_path_control(
            ("editor-path", entity_id),
            self.path.clone(),
            Some(self.detail.clone()),
            Label::new(self.path.clone()).text_xs().min_w_0().truncate(),
            cx,
        );
        let detail = self.detail.clone();
        let title_area = crate::pane_dock::attach_pane_drag(
            h_flex()
                .id(("v1-editor-title-drag", entity_id))
                .flex_1()
                .min_w_8()
                .h_full()
                .gap(px(4.0))
                .items_center()
                .overflow_hidden()
                .child(
                    div()
                        .flex_shrink_0()
                        .min_w_0()
                        .max_w_full()
                        .child(path_control),
                )
                .when(!compact, |row| {
                    row.child(div().flex_1()).child(
                        div()
                            .id(("editor-detail", entity_id))
                            .min_w_0()
                            .max_w(relative(0.55))
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(detail.clone())
                            .tooltip(move |window, cx| {
                                Tooltip::new(detail.clone()).build(window, cx)
                            }),
                    )
                }),
            self.pane_drag.clone(),
            self.title.clone(),
        );
        let mut content = v_flex()
            .key_context(key_context)
            .track_focus(&self.pane_focus)
            .flex_1()
            .min_h_0()
            .when(!self.in_diff, |column| {
                column.child(
                    h_flex()
                        .h(px(32.0))
                        .flex_shrink_0()
                        .px_3()
                        .gap_2()
                        .when(compact, |row| row.px_1().gap(px(3.0)))
                        .items_center()
                        .bg(cx.theme().title_bar)
                        .border_b_1()
                        .border_color(border)
                        .child(title_area)
                        .when(
                            cx.global::<Prefs>().cursor_navigation
                                && !self.image
                                && !self.binary
                                && !self.preview,
                            |row| {
                                row.child(
                                    Button::new("cursor-back")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::ChevronLeft)
                                        .tooltip(tr("上一个光标位置"))
                                        .disabled(self.history.back.is_empty())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.navigate_cursor(false, window, cx)
                                        })),
                                )
                                .child(
                                    Button::new("cursor-forward")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::ChevronRight)
                                        .tooltip(tr("下一个光标位置"))
                                        .disabled(self.history.forward.is_empty())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.navigate_cursor(true, window, cx)
                                        })),
                                )
                            },
                        )
                        .children(wrap_control)
                        .children(image_controls)
                        .children(self.markdown.then(|| {
                            let preview = self.preview;
                            Button::new("v1-editor-preview")
                                .ghost()
                                .xsmall()
                                .icon(if preview {
                                    IconName::FileText
                                } else {
                                    IconName::Eye
                                })
                                .tooltip(if preview {
                                    tr("编辑 Markdown")
                                } else {
                                    tr("预览 Markdown")
                                })
                                .when(!compact, |button| {
                                    button.label(if preview { tr("编辑") } else { tr("预览") })
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_markdown_preview(window, cx);
                                }))
                        }))
                        .children(state_label.map(|label| {
                            Label::new(label).text_xs().text_color(if read_only {
                                muted
                            } else {
                                warning
                            })
                        }))
                        .children(zoom_control)
                        .children(close_control),
                )
            })
            .children(truncated.then(|| {
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(muted)
                    .child(tr("文件较大，仅加载前半部分"))
            }));

        if let Some(error) = error {
            content = content.child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(danger)
                    .child(error),
            );
        }

        if external_dirty {
            content = content.child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .bg(banner_bg)
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(warning)
                            .child(tr("文件已在磁盘上修改；重新加载会丢弃当前编辑。")),
                    )
                    .child(
                        Button::new("v1-editor-reload-external")
                            .secondary()
                            .xsmall()
                            .label(tr("重新加载"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reload_from_disk(window, cx);
                            })),
                    )
                    .child(
                        Button::new("v1-editor-keep-external")
                            .ghost()
                            .xsmall()
                            .label(tr("保留编辑"))
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.keep_external_edits(cx);
                            })),
                    ),
            );
        }

        if conflict {
            content = content.child(
                h_flex()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_center()
                    .bg(banner_bg)
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(danger)
                            .child(tr("保存冲突：文件已在磁盘上修改，未保存的内容仍保留。")),
                    )
                    .child(
                        Button::new("v1-editor-conflict-reload")
                            .secondary()
                            .xsmall()
                            .label(tr("重新加载"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reload_from_disk(window, cx);
                            })),
                    )
                    .child(
                        Button::new("v1-editor-conflict-force")
                            .danger()
                            .xsmall()
                            .label(tr("强制保存"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save(window, cx, true);
                            })),
                    ),
            );
        }

        let body = if self.image {
            self.image_viewer(cx)
        } else if self.binary {
            v_flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .gap_2()
                .child(Label::new(tr("二进制文件，无法以文本显示")).text_sm())
                .child(
                    Label::new(tr("该文件类型没有内置预览"))
                        .text_xs()
                        .text_color(muted),
                )
                .into_any_element()
        } else if self.preview {
            self.markdown_preview(cx)
        } else {
            div()
                .flex_1()
                .min_h_0()
                .child(
                    Editor::new(&self.state)
                        .gutter_style(code_editor_gutter_style(cx))
                        .readonly(read_only)
                        .bordered(false)
                        .appearance(false)
                        .h(relative(1.0)),
                )
                .into_any_element()
        };

        content.child(body).size_full().bg(bg).text_color(fg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, VisualTestContext};

    #[test]
    fn cursor_navigation_merges_typing_and_discards_abandoned_branch() {
        let mut history = CursorHistory::default();
        let now = Instant::now();
        assert_eq!(history.step(false), None);
        assert!(history.record(20, now));
        assert!(!history.record(21, now));
        assert!(history.record(90, now));
        assert_eq!(history.step(false), Some(21));
        assert!(!history.record(21, now));
        assert_eq!(history.step(true), Some(90));
        assert_eq!(history.step(false), Some(21));
        assert!(history.record(22, now));
        assert_eq!(history.step(true), None);
        assert_eq!(history.step(false), Some(21));
        assert_eq!(history.step(false), Some(0));
    }

    struct EditorPaneHarness {
        pane: Entity<EditorPane>,
    }

    impl Render for EditorPaneHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.pane.clone())
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
            window.simulate_next_frame(cx);
        });
    }

    fn toggle_preview(pane: &Entity<EditorPane>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            pane.update(cx, |pane, cx| {
                assert!(pane.toggle_markdown_preview(window, cx));
            });
        });
    }

    #[test]
    fn markdown_inline_code_uses_the_active_theme_background() {
        let theme = Theme::default();
        let style = preview_style(&theme);
        assert_eq!(style.inline_code().background_color, Some(theme.accent));
    }

    #[test]
    fn search_selects_the_exact_utf8_occurrence_or_falls_back_for_stale_results() {
        let hit = SearchLocation {
            line: 2,
            range: 9..15,
            matched: "测试".into(),
        };
        let text = Rope::from("a\n测试 测试");
        assert_eq!(search_selection(&text, &hit), 9..15);
        assert_eq!(search_selection(&Rope::from("a\n测试X 另一个"), &hit), 2..2);
        assert_eq!(search_selection(&Rope::from("a"), &hit), 1..1);
    }

    #[test]
    fn search_lines_map_to_the_first_byte_of_each_line() {
        let text = Rope::from("alpha\n中文字\n\ntail");
        assert_eq!(line_start_offset(&text, 1), 0);
        assert_eq!(line_start_offset(&text, 2), 6);
        assert_eq!(line_start_offset(&text, 3), 16);
        assert_eq!(line_start_offset(&text, 4), 17);
        assert_eq!(line_start_offset(&text, 99), text.len());
    }

    #[test]
    fn extra_editor_languages_are_detected_by_filename_and_extension() {
        assert_eq!(editor_language("Dockerfile", "text"), "dockerfile");
        assert_eq!(editor_language("Dockerfile.dev", "text"), "dockerfile");
        assert_eq!(editor_language("Containerfile", "text"), "dockerfile");
        assert_eq!(editor_language("deploy.dockerfile", "text"), "dockerfile");
        assert_eq!(editor_language("script.TCL", "text"), "tcl");
        assert_eq!(editor_language("script.tk", "text"), "tcl");
        assert_eq!(editor_language("index.html", "text"), "html");
        assert_eq!(editor_language("style.css", "text"), "css");
    }

    #[test]
    fn markdown_scroll_anchor_round_trips_through_rendered_blocks() {
        let blocks = [
            BlockLineSpan {
                start_line: 0,
                end_line: 0,
            },
            BlockLineSpan {
                start_line: 2,
                end_line: 3,
            },
            BlockLineSpan {
                start_line: 5,
                end_line: 9,
            },
        ];
        let source = SourceAnchor {
            line: 6,
            fraction: 0.25,
        };
        let (block_ix, block_fraction) = preview_scroll_anchor(&blocks, source).unwrap();
        assert_eq!(block_ix, 2);
        assert!((block_fraction - 0.3125).abs() < 0.001);
        let restored = source_scroll_anchor(&blocks, block_ix, block_fraction).unwrap();
        assert_eq!(restored.line, source.line);
        assert!((restored.fraction - source.fraction).abs() < 0.001);
    }

    #[test]
    fn blank_lines_between_blocks_open_at_the_next_block() {
        let blocks = [
            BlockLineSpan {
                start_line: 0,
                end_line: 2,
            },
            BlockLineSpan {
                start_line: 5,
                end_line: 7,
            },
        ];
        let (block_ix, block_fraction) = preview_scroll_anchor(
            &blocks,
            SourceAnchor {
                line: 4,
                fraction: 0.0,
            },
        )
        .unwrap();
        assert_eq!(block_ix, 1);
        assert_eq!(block_fraction, 0.0);
    }

    #[gpui_kit::test]
    fn completing_a_save_preserves_input_that_arrived_during_the_write(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            prefs::install(cx);
            cx.global_mut::<Prefs>().auto_save = AutoSaveMode::Off;
        });
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pending.txt"), "first").unwrap();
        let backend = Backend::local(dir.path()).unwrap();
        let content = backend.read_file("pending.txt").fixture();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| EditorPane::new_diff(window, cx, &content, backend));
            pane.update(cx, |pane, cx| {
                pane.saving = true;
                pane.state
                    .update(cx, |s, cx| s.set_value("second + newer", window, cx));
                let written = WriteResult {
                    etag: "submitted".into(),
                    mtime: 2,
                    size: 6,
                    line_count: 1,
                };
                assert!(matches!(
                    pane.finish_save(Ok(written), "second", cx),
                    SaveOutcome::Saved
                ));
                assert!(pane.is_dirty());
                assert_eq!(pane.diff_etag(), Some("submitted"));
                assert_eq!(pane.state.read(cx).text().to_string(), "second + newer");
                pane.state
                    .update(cx, |s, cx| s.set_value("second", window, cx));
                pane.refresh_dirty(cx);
                assert!(!pane.is_dirty());
            });
            let harness = cx.new(|_| EditorPaneHarness { pane });
            gpui_kit::base::Root::new(harness, window, cx)
        });
        draw(cx);
    }

    #[gpui_kit::test]
    fn clicking_the_header_path_copies_it_and_confirms(cx: &mut TestAppContext) {
        use gpui_kit::base::test_support::find_all;
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::{ElementId, Modifiers};

        cx.update(|cx| {
            gpui_kit::init(cx);
            prefs::install(cx);
        });
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("src.txt"), "text\n").unwrap();
        let backend = Backend::local(dir.path()).unwrap();
        let content = backend.read_file("src.txt").fixture();
        let slot = Rc::new(RefCell::new(None));
        let slot_for_view = slot.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| EditorPane::new(window, cx, &content, backend));
            *slot_for_view.borrow_mut() = Some(pane.clone());
            let harness = cx.new(|_| EditorPaneHarness { pane });
            gpui_kit::base::Root::new(harness, window, cx)
        });
        cx.simulate_resize(gpui_kit::size(px(900.), px(600.)));
        let pane = slot.borrow_mut().take().unwrap();
        draw(cx);
        let id = ElementId::from(("editor-path", pane.entity_id()));
        let center = cx.update(|window, _| {
            find_all(window, &[], &id)
                .first()
                .unwrap_or_else(|| panic!("missing editor path"))
                .bounds()
                .center()
        });
        cx.simulate_click(center, Modifiers::default());
        draw(cx);
        cx.update(|window, cx| {
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some("src.txt")
            );
            assert_eq!(window.notifications(cx).len(), 1);
        });
    }

    #[gpui_kit::test]
    fn markdown_toggle_keeps_the_same_document_position(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            prefs::install(cx);
        });

        let markdown = (0..220)
            .map(|index| {
                format!(
                    "## Section {index}\n\nParagraph {index} with **bold** text and enough \
                     content to occupy real vertical space in both views.\n"
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let blocks = markdown::block_line_spans(&markdown);
        assert!(blocks.len() > 180);

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.md"), &markdown).unwrap();
        let backend = Backend::local(dir.path()).unwrap();
        let content = backend.read_file("notes.md").fixture();

        let slot = Rc::new(RefCell::new(None));
        let slot_for_view = slot.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let pane = cx.new(|cx| EditorPane::new(window, cx, &content, backend));
            *slot_for_view.borrow_mut() = Some(pane.clone());
            let harness = cx.new(|_| EditorPaneHarness { pane });
            gpui_kit::base::Root::new(harness, window, cx)
        });
        let pane = slot.borrow_mut().take().expect("editor pane");
        for _ in 0..3 {
            draw(cx);
        }

        toggle_preview(&pane, cx);
        for _ in 0..4 {
            draw(cx);
        }

        let preview_state = cx
            .read(|cx| pane.read(cx).preview_state.clone())
            .expect("preview state retained");
        let preview_block = 90;
        preview_state.update(cx, |state, cx| {
            state.list_state().scroll_to(ListOffset {
                item_ix: preview_block,
                offset_in_item: px(0.0),
            });
            cx.notify();
        });
        for _ in 0..3 {
            draw(cx);
        }

        toggle_preview(&pane, cx);
        for _ in 0..3 {
            draw(cx);
        }
        let expected_line = blocks[preview_block].start_line;
        let (scroll_y, expected_y) = cx.read(|cx| {
            let state = pane.read(cx).state.read(cx);
            let line_height = f64::from(f32::from(state.line_height().expect("editor laid out")));
            (state.scroll_y_f64(), -(expected_line as f64 * line_height))
        });
        assert!(
            (scroll_y - expected_y).abs() < 1.0,
            "preview block {preview_block} should resume editor at line {expected_line}: \
             expected y {expected_y}, got {scroll_y}"
        );

        let editor_block = 140;
        let editor_line = blocks[editor_block].start_line;
        let line_height = cx.read(|cx| {
            f64::from(f32::from(
                pane.read(cx)
                    .state
                    .read(cx)
                    .line_height()
                    .expect("editor laid out"),
            ))
        });
        let editor_state = cx.read(|cx| pane.read(cx).state.clone());
        editor_state.update(cx, |state, cx| {
            state.set_scroll_y_f64(-(editor_line as f64 * line_height), cx);
        });
        for _ in 0..3 {
            draw(cx);
        }

        toggle_preview(&pane, cx);
        for _ in 0..5 {
            draw(cx);
        }
        let top = cx.read(|cx| preview_state.read(cx).list_state().logical_scroll_top());
        assert_eq!(
            top.item_ix, editor_block,
            "editor line {editor_line} should resume preview at block {editor_block}"
        );
        assert!(
            f32::from(top.offset_in_item).abs() < 1.0,
            "block start should align with the preview viewport top"
        );
    }

    #[test]
    fn dockerfile_and_tcl_highlight_queries_compile() {
        register_extra_grammars();
        for language in ["dockerfile", "tcl"] {
            let config = LanguageRegistry::singleton()
                .language(language)
                .expect("extra grammar registered");
            let grammar = config.language.expect("grammar present");
            tree_sitter::Query::new(&grammar, &config.highlights)
                .unwrap_or_else(|error| panic!("{language} query: {error}"));
        }
    }
}
