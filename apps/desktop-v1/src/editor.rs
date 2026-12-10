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
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use cob_fs::{FileContent, FsError, WriteResult};
use gpui_kit::assets::IconName;
use gpui_kit::base::input::{
    FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter, InputHighlighterFactory,
};
use gpui_kit::base::text::{TextView, TextViewStyle};
use gpui_kit::component::Theme;
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Editor, EditorState, InputEvent},
    label::Label,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Bounds, Context, Corners, CursorStyle, DragMoveEvent, ElementId, Entity,
    EventEmitter, FocusHandle, HighlightStyle, ImgResourceLoader, MouseButton, MouseDownEvent,
    Pixels, Point, Render, Resource, ScrollDelta, ScrollEvent, SharedString, Size, Subscription,
    Task, Window, canvas, div, px, relative,
};
use ropey::Rope;
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};
use syntect::util::LinesWithEndings;

use crate::backend::Backend;
use crate::editor_model::{DiskVerdict, OpenBuffer};
use crate::i18n::{tr, tr_args};
use crate::image_viewer::{
    IMAGE_MAX_SCALE, IMAGE_MIN_SCALE, IMAGE_SVG_SUPERSAMPLE, IMAGE_ZOOM_BUTTON_STEP,
    IMAGE_ZOOM_STEP, ImageAnimation, ImagePanDrag, ImageViewerMetrics, image_anchor_zoom,
    image_clamp_pan, image_fit_scale, image_frame_index, schedule_image_frame,
};
use crate::markdown::{self, ImageBases, MAX_PREVIEW_BYTES};
use crate::prefs::{self, AutoSaveMode, Prefs};

const BACKGROUND_MARKDOWN_HIGHLIGHT_BYTES: usize = 1024;
const BACKGROUND_HIGHLIGHT_DEBOUNCE: Duration = Duration::from_millis(75);

static MARKDOWN_SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);

type NamedHighlights = Vec<(Range<usize>, &'static str)>;

/// Signals the shell that the buffer's saved/clean state changed. The dirty
/// flag drives the tab title, which the shell renders, so the pane must tell
/// its parent when it flips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    /// The dirty flag flipped.
    Changed,
    /// The file was written; Git views should refresh.
    Saved,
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

struct BackgroundMarkdownHighlighter {
    language: SharedString,
    highlights: Rc<RefCell<NamedHighlights>>,
    generation: Rc<Cell<u64>>,
    parse_task: Option<Task<()>>,
}

impl BackgroundMarkdownHighlighter {
    fn new(language: &str) -> Self {
        Self {
            language: language.to_string().into(),
            highlights: Rc::default(),
            generation: Rc::default(),
            parse_task: None,
        }
    }
}

impl InputHighlighter for BackgroundMarkdownHighlighter {
    fn language(&self) -> SharedString {
        self.language.clone()
    }

    fn update(
        &mut self,
        edit: Option<InputEdit>,
        text: &Rope,
        _folding: bool,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        if let Some(edit) = edit {
            shift_highlights(&mut self.highlights.borrow_mut(), &edit);
        }

        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        let generation_ref = self.generation.clone();
        let highlights = self.highlights.clone();
        let language = self.language.to_string();
        let text = text.to_string();
        self.parse_task = Some(cx.spawn_in(window, async move |entity, cx| {
            cx.background_executor()
                .timer(BACKGROUND_HIGHLIGHT_DEBOUNCE)
                .await;
            let parsed = cx
                .background_executor()
                .spawn(async move { parse_markdown_highlights(&language, &text) })
                .await;
            if generation_ref.get() != generation {
                return;
            }
            *highlights.borrow_mut() = parsed;
            let _ = entity.update(cx, |_, cx| cx.notify());
        }));
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        resolve_highlight_styles(&self.highlights.borrow(), range, resolver)
    }

    fn fold_ranges(&self, _: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

fn background_markdown_highlighter_factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        Some(Box::new(BackgroundMarkdownHighlighter::new(language)) as Box<dyn InputHighlighter>)
    })
}

fn parse_markdown_highlights(language: &str, text: &str) -> NamedHighlights {
    let syntaxes = &*MARKDOWN_SYNTAXES;
    let syntax = syntaxes
        .find_syntax_by_token(language)
        .or_else(|| syntaxes.find_syntax_by_extension("md"));
    let Some(syntax) = syntax else {
        return Vec::new();
    };

    let mut parser = ParseState::new(syntax);
    let mut scopes = ScopeStack::new();
    let mut names = HashMap::<Scope, Option<&'static str>>::new();
    let mut highlights = NamedHighlights::new();
    let mut offset = 0;

    for line in LinesWithEndings::from(text) {
        if let Ok(operations) = parser.parse_line(line, syntaxes) {
            let mut cursor = 0;
            for (index, operation) in operations {
                push_highlight(
                    offset + cursor..offset + index,
                    &scopes,
                    &mut names,
                    &mut highlights,
                );
                let _ = scopes.apply(&operation);
                cursor = index;
            }
            push_highlight(
                offset + cursor..offset + line.len(),
                &scopes,
                &mut names,
                &mut highlights,
            );
        }
        offset += line.len();
    }
    highlights
}

fn push_highlight(
    range: Range<usize>,
    scopes: &ScopeStack,
    names: &mut HashMap<Scope, Option<&'static str>>,
    highlights: &mut NamedHighlights,
) {
    if range.is_empty() {
        return;
    }
    let name = scopes
        .scopes
        .iter()
        .rev()
        .find_map(|scope| *names.entry(*scope).or_insert_with(|| semantic_name(*scope)));
    if let Some(name) = name {
        match highlights.last_mut() {
            Some((last, last_name)) if last.end == range.start && *last_name == name => {
                last.end = range.end;
            }
            _ => highlights.push((range, name)),
        }
    }
}

fn semantic_name(scope: Scope) -> Option<&'static str> {
    let scope = scope.build_string();
    let is = |prefix: &str| {
        scope == prefix
            || scope
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.'))
    };

    if is("punctuation.definition.string")
        || is("punctuation.definition.comment")
        || is("invalid")
        || is("meta")
        || is("source")
        || is("text")
    {
        return None;
    }
    Some(
        if is("comment.block.documentation") || is("comment.line.documentation") {
            "comment.doc"
        } else if is("comment") {
            "comment"
        } else if is("constant.character.escape") {
            "string.escape"
        } else if is("string.regexp") {
            "string.regex"
        } else if is("string") {
            "string"
        } else if is("constant.numeric") {
            "number"
        } else if is("constant.language.boolean") {
            "boolean"
        } else if is("keyword.operator") {
            "operator"
        } else if is("keyword.control.import") || is("meta.preprocessor") {
            "preproc"
        } else if is("keyword") || is("storage.modifier") {
            "keyword"
        } else if is("entity.name.function") || is("support.function") || is("variable.function") {
            "function"
        } else if is("entity.name.section") || is("markup.heading") {
            "title"
        } else if is("markup.bold") {
            "emphasis.strong"
        } else if is("markup.italic") {
            "emphasis"
        } else if is("markup.underline.link") {
            "link_uri"
        } else if is("markup.raw") {
            "text.literal"
        } else if is("markup.list") {
            "punctuation.list_marker"
        } else if is("punctuation.section") || is("punctuation.definition.block") {
            "punctuation.bracket"
        } else if is("punctuation.separator") || is("punctuation.terminator") {
            "punctuation.delimiter"
        } else if is("punctuation") {
            "punctuation"
        } else if is("variable") {
            "variable"
        } else {
            return None;
        },
    )
}

fn resolve_highlight_styles(
    highlights: &NamedHighlights,
    range: &Range<usize>,
    resolver: &dyn HighlightStyleResolver,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let first = highlights.partition_point(|(highlight, _)| highlight.end <= range.start);
    let mut runs = Vec::new();
    let mut cursor = range.start;

    for (highlight, name) in &highlights[first..] {
        if highlight.start >= range.end {
            break;
        }
        let start = highlight.start.max(range.start);
        let end = highlight.end.min(range.end);
        if start >= end || end <= cursor {
            continue;
        }
        if cursor < start {
            runs.push((cursor..start, HighlightStyle::default()));
        }
        runs.push((start..end, resolver.style(name).unwrap_or_default()));
        cursor = end;
    }

    if cursor < range.end {
        runs.push((cursor..range.end, HighlightStyle::default()));
    }
    runs
}

fn shift_highlights(highlights: &mut NamedHighlights, edit: &InputEdit) {
    let delta = edit.new_end_byte as isize - edit.old_end_byte as isize;
    highlights.retain_mut(|(range, _)| {
        if range.end <= edit.start_byte {
            true
        } else if range.start >= edit.old_end_byte {
            range.start = range.start.saturating_add_signed(delta);
            range.end = range.end.saturating_add_signed(delta);
            true
        } else {
            false
        }
    });
}

pub struct EditorPane {
    path: SharedString,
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
    _state_sub: Subscription,
}

impl EditorPane {
    pub fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        content: &FileContent,
        backend: Backend,
    ) -> Self {
        let name = content
            .path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&content.path)
            .to_string();
        let detail = describe(content);
        // syntect resolves both names and extensions; the extension is the
        // most reliable token (`rs` for Rust, `toml`, `json`, ...).
        let language = content
            .path
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_string())
            .unwrap_or_else(|| content.language.clone());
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
        let background_markdown = markdown && text.len() >= BACKGROUND_MARKDOWN_HIGHLIGHT_BYTES;
        let state_language = language.clone();
        let state = {
            // Reborrow so the `move` closure does not consume the caller's
            // `&mut Window`; `cx.new` calls it synchronously.
            let window = &mut *window;
            cx.new(move |cx| {
                let mut state = EditorState::new(window, cx).default_value(text);
                if background_markdown {
                    state.set_highlighter_factory(background_markdown_highlighter_factory(), cx);
                }
                let mut state = state.language(state_language).soft_wrap(false);
                if read_only {
                    state.set_readonly(true, cx);
                }
                state
            })
        };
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
            path: content.path.clone().into(),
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
            _state_sub: state_sub,
        }
    }

    pub fn title(&self) -> SharedString {
        self.title.clone()
    }

    pub fn path(&self) -> &SharedString {
        &self.path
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
        self.path = new_path.clone().into();
        if let Some(root) = &self.root {
            // `root` only exists for a local workspace; a remote editor keeps
            // its display-only absolute path untouched.
            let abs_path = root.join(&new_path);
            self.base_dir = abs_path.parent().map(std::path::Path::to_path_buf);
            self.abs_path = abs_path;
        }
        cx.notify();
        true
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if self.preview {
            self.pane_focus.focus(window, cx);
        } else {
            self.state.update(cx, |state, cx| state.focus(window, cx));
        }
    }

    /// Toggle the rendered Markdown view. Files without Markdown handling
    /// leave the shortcut untouched.
    pub(crate) fn toggle_markdown_preview(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.markdown {
            return false;
        }
        self.preview = !self.preview;
        self.focus(window, cx);
        cx.notify();
        true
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
        _window: &mut Window,
        cx: &mut Context<Self>,
        force: bool,
    ) -> SaveOutcome {
        if self.read_only {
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
            &self.path,
            &text,
            encoding,
            eol,
            expected.as_deref(),
            force,
        );
        match reply {
            crate::backend::FsReply::Ready(result) => self.finish_save(result, cx),
            crate::backend::FsReply::Pending(receiver) => {
                self.saving = true;
                cx.spawn(async move |this, cx| {
                    let result = receiver
                        .recv()
                        .await
                        .unwrap_or_else(|_| Err(FsError::Io(tr("保存结束但没有结果").to_string())));
                    let _ = this.update(cx, |this, cx| {
                        this.finish_save(result, cx);
                    });
                })
                .detach();
                SaveOutcome::Pending
            }
        }
    }

    fn finish_save(
        &mut self,
        result: Result<WriteResult, FsError>,
        cx: &mut Context<Self>,
    ) -> SaveOutcome {
        self.saving = false;
        match result {
            Ok(written) => {
                let text = self.state.read(cx).text().to_string();
                self.buffer.adopt_saved(&text, &written);
                self.dirty = false;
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
        let reply = self.backend.read_file(&self.path);
        match reply {
            crate::backend::FsReply::Ready(result) => {
                self.apply_read(result, window, cx);
            }
            crate::backend::FsReply::Pending(receiver) => {
                cx.spawn_in(window, async move |this, cx| {
                    let result = receiver
                        .recv()
                        .await
                        .unwrap_or_else(|_| Err(FsError::Io(tr("读取结束但没有结果").to_string())));
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.apply_read(result, window, cx);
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
            Ok(content) => self.apply_content(content, window, cx),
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
        let reply = self.backend.stat(&self.path);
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
    fn markdown_preview(&self, cx: &mut Context<Self>) -> AnyElement {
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
            },
        );
        TextView::markdown(
            ElementId::Name(SharedString::from(format!("v1-md-preview-{}", self.path))),
            SharedString::from(source),
        )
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.first_paint_logged {
            self.first_paint_logged = true;
            // Evidence for the P1 large-file first-frame check; documents up
            // to 64 KiB parse syntect synchronously in this paint, larger ones
            // schedule a background parse.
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
        let image_controls = self.image.then(|| self.image_zoom_controls(cx));
        let wrap_control = (!self.image && !self.binary).then(|| {
            Button::new("v1-editor-soft-wrap")
                .ghost()
                .xsmall()
                .selected(self.soft_wrap)
                .toggled(self.soft_wrap)
                .tooltip(tr("自动换行（关闭时支持横向滚动）"))
                .label(tr("换行"))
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

        let key_context = if self.markdown {
            "MarkdownEditor"
        } else {
            "EditorPane"
        };
        let mut content = v_flex()
            .key_context(key_context)
            .track_focus(&self.pane_focus)
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(32.0))
                    .flex_shrink_0()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .child(Label::new(self.path.clone()).text_xs())
                    .child(div().flex_1())
                    .child(Label::new(self.detail.clone()).text_xs().text_color(muted))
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
                            .label(if preview { tr("编辑") } else { tr("预览") })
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
                    })),
            )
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

    struct TestResolver;

    impl HighlightStyleResolver for TestResolver {
        fn style(&self, _: &str) -> Option<HighlightStyle> {
            Some(HighlightStyle::default())
        }
    }

    #[test]
    fn background_markdown_highlighter_keeps_markdown_semantics() {
        let highlights = parse_markdown_highlights("md", "# Title\n\n**bold** and *italic*\n");
        let names = highlights.iter().map(|(_, name)| *name).collect::<Vec<_>>();
        assert!(names.contains(&"title"));
        assert!(names.contains(&"emphasis.strong"));
        assert!(names.contains(&"emphasis"));
    }

    #[test]
    fn highlight_styles_cover_the_requested_range_without_gaps() {
        let highlights = vec![(1..2, "keyword"), (3..4, "string")];
        let runs = resolve_highlight_styles(&highlights, &(0..5), &TestResolver);
        assert_eq!(runs.first().map(|(range, _)| range.start), Some(0));
        assert_eq!(runs.last().map(|(range, _)| range.end), Some(5));
        assert!(runs.windows(2).all(|pair| pair[0].0.end == pair[1].0.start));
    }

    #[test]
    fn markdown_inline_code_uses_the_active_theme_background() {
        let theme = Theme::default();
        let style = preview_style(&theme);
        assert_eq!(style.inline_code().background_color, Some(theme.accent));
    }
}
