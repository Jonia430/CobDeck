//! A small single-line text field, enough for dialogs and forms.
//!
//! Every input in the app (workspace rename, git commit message, palette,
//! search bars, find/replace) is this widget, so caret and selection behaviour
//! only has to be implemented once: `Ctrl+A` selects everything, arrows move
//! the caret (and collapse a selection), `Shift+arrows` extend it, and typing /
//! pasting replaces the selection.

use std::borrow::Cow;
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    AnyElement, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler,
    EntityInputHandler, FocusHandle, Font, Hsla, KeyDownEvent, MouseButton, PathBuilder, Pixels,
    Point, Render, ShapedLine, SharedString, TextAlign, TextRun, UTF16Selection, Window, canvas,
    div, fill, point, px, size,
};

use super::material;
use super::tooltip::TextTooltip;

const MULTILINE_PADDING_X: f32 = 8.0;
const MULTILINE_PADDING_Y: f32 = 6.0;
/// Single-line fields use `px_2`; text hit-testing needs the same inset.
const SINGLE_LINE_PADDING_X: f32 = 8.0;
/// Width a secret field reserves at its trailing edge for the reveal eye.
const SECRET_EYE_SLOT: f32 = 30.0;
/// Right inset of a secret field: the eye's slot plus the normal padding, so
/// the caret and the bullets stop before the eye instead of running under it.
const SECRET_EYE_INSET: f32 = SINGLE_LINE_PADDING_X + SECRET_EYE_SLOT;
/// Painted size of the eye inside its hover pill.
const SECRET_EYE_WIDTH: f32 = 18.0;
const SECRET_EYE_HEIGHT: f32 = 12.0;
/// Square hover pill around the eye; it is centred in `SECRET_EYE_SLOT`.
const SECRET_EYE_PILL: f32 = 24.0;

/// One step of the input's undo history.
#[derive(Clone, Debug, PartialEq)]
struct EditSnapshot {
    value: String,
    caret: usize,
    anchor: Option<usize>,
}

/// Undo/redo for a single-line input. Typing runs merge into one step so
/// `Ctrl+Z` removes the whole run instead of one character at a time.
#[derive(Default)]
struct EditHistory {
    undo: Vec<EditSnapshot>,
    redo: Vec<EditSnapshot>,
}

impl EditHistory {
    /// Remember `snapshot`. `merge` extends the previous step (the next
    /// character of the same typing run) instead of pushing a new one.
    fn record(&mut self, snapshot: EditSnapshot, merge: bool) {
        if merge && !self.undo.is_empty() {
            return;
        }
        self.redo.clear();
        if self.undo.last() == Some(&snapshot) {
            return;
        }
        self.undo.push(snapshot);
        if self.undo.len() > MAX_HISTORY {
            self.undo.remove(0);
        }
    }

    fn undo(&mut self, current: EditSnapshot) -> Option<EditSnapshot> {
        let previous = self.undo.pop()?;
        self.redo.push(current);
        if self.redo.len() > MAX_HISTORY {
            self.redo.remove(0);
        }
        Some(previous)
    }

    fn redo(&mut self, current: EditSnapshot) -> Option<EditSnapshot> {
        let next = self.redo.pop()?;
        self.undo.push(current);
        if self.undo.len() > MAX_HISTORY {
            self.undo.remove(0);
        }
        Some(next)
    }
}

const MAX_HISTORY: usize = 100;

/// One visual (wrapped) line of the value, shaped and ready to paint.
struct VisualLine {
    /// Byte range of this line in the value.
    start: usize,
    end: usize,
    /// `None` for an empty line, which has nothing to shape.
    shaped: Option<ShapedLine>,
}

/// Everything that changes the wrapped lines. Comparing it avoids re-shaping a
/// field that merely repaints, which is the common case.
#[derive(Clone, PartialEq, Eq)]
struct LineCacheKey {
    /// `TextField::value_revision` — bumped on every edit.
    revision: u64,
    /// Wrap width in logical pixels, as bits so the key can be `Eq`.
    width: u32,
    font_size: u32,
    /// The text colour is part of the shaped run.
    color: u32,
    font: Font,
}

/// Wrapped lines for one value/font/width state.
///
/// The multi-line renderer used to shape every line twice per frame: once to
/// compute the wrap breaks and once to paint. Wrapping and shaping now happen
/// only when the value, the font or the width changes; a repaint reuses the
/// shaped runs.
struct LineCache {
    key: LineCacheKey,
    /// The value the line ranges index into. Shared with the paint and click
    /// closures so a frame never clones the buffer.
    text: SharedString,
    lines: Rc<Vec<VisualLine>>,
}

pub struct TextField {
    value: String,
    placeholder: SharedString,
    masked: bool,
    /// Credentials reject non-ASCII input so an active IME cannot silently
    /// change a password into different text.
    ascii_only: bool,
    /// `Some` makes this a secret input: an eye is painted inside the trailing
    /// edge and flips `masked`; the string is the eye's tooltip. Ordinary
    /// inputs stay `None` and never reserve that space.
    secret: Option<SharedString>,
    height: f32,
    focus: FocusHandle,
    /// Caret position as a byte offset into `value`, always on a char boundary.
    caret: usize,
    /// The other end of the selection; `Some` only while a selection is active.
    anchor: Option<usize>,
    /// UTF-8 byte range currently owned by the IME composition.
    marked_range: Option<Range<usize>>,
    /// The platform IME still owns input. Sogou can draw the pinyin in its own
    /// popup and send an empty composition string. That is not the end of the
    /// composition: Backspace and Enter must stay with the IME until it commits
    /// or cancels, or they edit and submit the field's existing value instead.
    ime_composition_active: bool,
    /// `platform::ime_composition_generation` when the composition began.
    /// Windows ends it with WM_IME_ENDCOMPOSITION (which gpui-fast does not
    /// forward); a changed generation means the IME no longer owns input.
    ime_generation: u64,
    history: EditHistory,
    /// The last edit was a typed character, so the next one joins its undo step.
    typing: bool,
    /// Multi-line commit input: Enter inserts a newline.
    multiline: bool,
    /// Wrap visual lines at the measured field width and grow with content.
    /// Every form input uses this; compact inline editors opt out.
    wrap: bool,
    wrap_width: f32,
    /// Last painted width. Wrapping follows the real layout width instead of a
    /// fixed constant, so resizing a window or a dock re-flows the value.
    width_hint: Rc<Cell<f32>>,
    /// Initial inline edits select only the stem. Keep the end of the value in
    /// view (extension included) until the user edits or moves the caret, the
    /// same tail view a native input shows after focusing a long file name.
    reveal_trailing_text: bool,
    /// Inline edits scroll horizontally so the caret stays visible. Ordinary
    /// form fields keep their existing single-line layout.
    scroll_caret_into_view: bool,
    /// Last painted bounds, used to map a click back to a character.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Bumped on every value change, invalidating `line_cache`.
    value_revision: u64,
    line_cache: Option<LineCache>,
    /// Left button went down in the field and has not come up yet, so pointer
    /// moves extend the selection.
    selecting: bool,
}

impl TextField {
    pub fn new(
        value: impl Into<String>,
        placeholder: impl Into<SharedString>,
        masked: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let value = value.into();
        let caret = value.len();
        Self {
            value,
            placeholder: placeholder.into(),
            masked,
            ascii_only: false,
            secret: None,
            height: 31.0,
            focus: cx.focus_handle(),
            caret,
            anchor: None,
            marked_range: None,
            ime_composition_active: false,
            ime_generation: 0,
            history: EditHistory::default(),
            typing: false,
            multiline: false,
            wrap: true,
            wrap_width: 320.0,
            width_hint: Rc::new(Cell::new(0.0)),
            reveal_trailing_text: false,
            scroll_caret_into_view: false,
            bounds: Rc::new(Cell::new(Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(0.0), px(0.0)),
            ))),
            value_revision: 0,
            line_cache: None,
            selecting: false,
        }
    }

    /// Pre-select the initial value so typing replaces it, like a rename box.
    pub fn select_all_on_type(mut self) -> Self {
        self.anchor = Some(0);
        self.caret = self.value.len();
        self
    }

    /// Select `range` on first typing. When the selection leaves a suffix,
    /// start with the field scrolled to the end so the extension stays visible,
    /// matching a native input that focuses at the end of a long name.
    pub fn select_range_on_type(mut self, range: Range<usize>) -> Self {
        let start = floor_char_boundary(&self.value, range.start);
        let end = floor_char_boundary(&self.value, range.end).max(start);
        self.anchor = (start < end).then_some(start);
        self.caret = end;
        self.reveal_trailing_text = end < self.value.len();
        self.scroll_caret_into_view = true;
        self
    }

    /// Shorter body for inline editors embedded in a list row. These rows keep
    /// a uniform height, so they stay on one line.
    pub fn compact(mut self) -> Self {
        self.height = 24.0;
        self.wrap = false;
        self
    }

    /// Turn this into a multi-line input: Enter inserts a newline instead of
    /// being left to the surrounding dialog. Wrapping is already the default.
    pub fn multiline(mut self) -> Self {
        self.multiline = true;
        self.wrap = true;
        self.wrap_width = 320.0;
        self
    }

    /// Width used to wrap visual lines: the real layout width once the field
    /// has been painted, otherwise the explicit hint.
    fn effective_wrap_width(&self) -> f32 {
        if self.wrap && !self.masked {
            let measured = self.width_hint.get();
            if measured > 0.0 {
                return measured;
            }
        }
        self.wrap_width
    }

    /// The outer width available to the input, in logical pixels.
    pub fn set_wrap_width(&mut self, width: f32, cx: &mut Context<Self>) {
        let width = width.max(80.0);
        if (self.wrap_width - width).abs() > 0.5 {
            self.wrap_width = width;
            cx.notify();
        }
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.value.clear();
        self.touch();
        self.caret = 0;
        self.anchor = None;
        self.marked_range = None;
        self.ime_composition_active = false;
        self.history = EditHistory::default();
        self.typing = false;
        cx.notify();
    }

    /// Replace the whole value, for example when a saved SSH profile is picked.
    /// The caret goes to the end and the undo history starts clean.
    pub fn set_value(&mut self, value: impl Into<String>, cx: &mut Context<Self>) {
        let value = value.into();
        self.value = filter_input_text(&value, self.ascii_only).into_owned();
        self.touch();
        self.caret = self.value.len();
        self.anchor = None;
        self.marked_range = None;
        self.ime_composition_active = false;
        self.history = EditHistory::default();
        self.typing = false;
        cx.notify();
    }

    /// Select the whole value so the next keystroke replaces it.
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.anchor = Some(0);
        self.caret = self.value.len();
        self.reveal_trailing_text = false;
        self.typing = false;
        cx.notify();
    }

    /// Show or hide a masked value. Masking also selects the single-line
    /// renderer, so the shaped line cache must be invalidated.
    pub fn set_masked(&mut self, masked: bool, cx: &mut Context<Self>) {
        if self.masked == masked {
            return;
        }
        self.masked = masked;
        self.reveal_trailing_text = false;
        self.touch();
        cx.notify();
    }

    /// Make this a secret field: the reveal eye is painted inside the trailing
    /// edge, so text and caret never run under it, and clicking it flips the
    /// mask in place. `set_secret_tooltip` supplies its hover text afterwards,
    /// because the widget itself is not localised.
    pub fn secret(mut self) -> Self {
        self.secret = Some("".into());
        self
    }

    /// Reject non-ASCII text from typing, IME commits and pasting.
    pub fn ascii_only(mut self) -> Self {
        self.ascii_only = true;
        self
    }

    /// Refresh the reveal eye's tooltip, for a language change while the form
    /// is alive. Ignored by ordinary (non-secret) fields.
    pub fn set_secret_tooltip(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        if self.secret.is_none() {
            return;
        }
        let text = text.into();
        if self.secret.as_ref() == Some(&text) {
            return;
        }
        self.secret = Some(text);
        cx.notify();
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// Whether an IME composition owns the next Enter/Escape. Callers that
    /// commit on those keys must leave them to the input method first.
    pub fn is_composing(&self) -> bool {
        ime_is_composing(
            self.ime_composition_active,
            self.ime_generation,
            crate::platform::ime_composition_generation(),
        )
    }

    fn snapshot(&self) -> EditSnapshot {
        EditSnapshot {
            value: self.value.clone(),
            caret: self.caret,
            anchor: self.anchor,
        }
    }

    fn restore(&mut self, snapshot: EditSnapshot) {
        self.value = snapshot.value;
        self.touch();
        self.caret = snapshot.caret.min(self.value.len());
        self.anchor = snapshot.anchor.map(|anchor| anchor.min(self.value.len()));
        self.marked_range = None;
        self.ime_composition_active = false;
        self.reveal_trailing_text = false;
        self.typing = false;
    }

    fn undo_step(&mut self) -> bool {
        let current = self.snapshot();
        let Some(previous) = self.history.undo(current) else {
            return false;
        };
        self.restore(previous);
        true
    }

    fn redo_step(&mut self) -> bool {
        let current = self.snapshot();
        let Some(next) = self.history.redo(current) else {
            return false;
        };
        self.restore(next);
        true
    }

    /// The selected byte range, if the caret and the anchor differ.
    fn selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor?;
        let (start, end) = if anchor <= self.caret {
            (anchor, self.caret)
        } else {
            (self.caret, anchor)
        };
        (start < end).then_some(start..end)
    }

    fn set_caret(&mut self, caret: usize, extend: bool) {
        let caret = floor_char_boundary(&self.value, caret);
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.caret);
            }
        } else {
            self.anchor = None;
        }
        self.caret = caret;
        self.reveal_trailing_text = false;
        self.typing = false;
    }

    fn prev_boundary(text: &str, offset: usize) -> usize {
        text[..floor_char_boundary(text, offset)]
            .char_indices()
            .next_back()
            .map(|(index, _)| index)
            .unwrap_or(0)
    }

    fn next_boundary(text: &str, offset: usize) -> usize {
        let offset = floor_char_boundary(text, offset);
        text[offset..]
            .chars()
            .next()
            .map(|ch| offset + ch.len_utf8())
            .unwrap_or(offset)
    }

    /// Replace `range` and leave the caret after the inserted text.
    fn replace_range(&mut self, range: Range<usize>, text: &str) -> usize {
        let start = range.start.min(self.value.len());
        let end = range.end.min(self.value.len()).max(start);
        self.value.replace_range(start..end, text);
        self.touch();
        self.anchor = None;
        self.caret = start + text.len();
        self.reveal_trailing_text = false;
        self.caret
    }

    /// Invalidate the wrapped-line cache after a value change.
    fn touch(&mut self) {
        self.value_revision = self.value_revision.wrapping_add(1);
        self.reveal_trailing_text = false;
    }

    /// Insert text over the selection. `typed` marks a single typed character,
    /// which extends the current undo step instead of starting a new one.
    fn insert(&mut self, text: &str, typed: bool) {
        let text = filter_input_text(text, self.ascii_only);
        if text.is_empty() {
            return;
        }
        let range = self.selection().unwrap_or_else(|| self.caret..self.caret);
        self.history.record(self.snapshot(), typed && self.typing);
        self.replace_range(range, &text);
        self.typing = typed;
    }

    fn delete_backward(&mut self) -> bool {
        let range = self.selection().unwrap_or_else(|| {
            let start = Self::prev_boundary(&self.value, self.caret);
            start..self.caret
        });
        if range.is_empty() {
            return false;
        }
        self.history.record(self.snapshot(), false);
        self.replace_range(range, "");
        self.typing = false;
        true
    }

    fn delete_forward(&mut self) -> bool {
        let range = self
            .selection()
            .unwrap_or_else(|| self.caret..Self::next_boundary(&self.value, self.caret));
        if range.is_empty() {
            return false;
        }
        self.history.record(self.snapshot(), false);
        self.replace_range(range, "");
        self.typing = false;
        true
    }

    /// Font and size used to shape both wrapped lines and the click hit test.
    /// `text_sm` is 0.875 rem, so the field follows the window's interface
    /// scale instead of pinning 14 px.
    fn text_metrics(window: &Window) -> (gpui::Font, Pixels) {
        let style = window.text_style();
        (style.font(), window.rem_size() * 0.875)
    }

    /// Height of one wrapped line at the current interface scale. 1.25 rem is
    /// the historical 20 px line box at the default UI font size.
    fn line_height(window: &Window) -> f32 {
        f32::from(window.rem_size()) * 1.25
    }

    fn run_for(text: &str, font: gpui::Font, color: Hsla) -> TextRun {
        TextRun {
            len: text.len(),
            font,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }
    }

    /// Selected text needs a stronger tint than `accent_bg` (a 10% mix):
    /// otherwise `Ctrl+A` in a short field was nearly invisible.
    fn selection_background() -> Hsla {
        let theme = crate::theme::snapshot();
        let mut color = Hsla::from(gpui::rgb(theme.accent));
        color.a = 0.35;
        color
    }

    /// Map a pointer position inside a single-line field to a byte offset in
    /// `value`. Masked fields hit-test the bullet string, which has one glyph
    /// per character, and map the result back to the real string.
    fn index_for_position(&self, position: Point<Pixels>, masked: bool, window: &Window) -> usize {
        let theme = crate::theme::snapshot();
        let bounds = self.bounds.get();
        if bounds.size.width <= px(0.0) {
            return self.caret;
        }
        let display: SharedString = if masked {
            "•".repeat(self.value.chars().count()).into()
        } else {
            self.value.clone().into()
        };
        if display.is_empty() {
            return 0;
        }
        let (font, font_size) = Self::text_metrics(window);
        let color = Hsla::from(gpui::rgb(theme.text));
        let shaped = window.text_system().shape_line(
            display.clone(),
            font_size,
            &[Self::run_for(&display, font, color)],
            None,
        );
        let offset = self.single_line_scroll_offset(bounds, window);
        let x = f32::from(position.x - bounds.origin.x) - SINGLE_LINE_PADDING_X + offset;
        let index = shaped
            .closest_index_for_x(px(x.max(0.0)))
            .min(display.len());
        if masked {
            let chars = display[..index].chars().count();
            self.value
                .char_indices()
                .nth(chars)
                .map(|(offset, _)| offset)
                .unwrap_or(self.value.len())
        } else {
            index
        }
    }

    /// Horizontal scroll needed to keep the caret visible. Inline rename can
    /// additionally scroll to the end so the unselected extension remains in
    /// view while the stem is selected, like VS Code's explorer rename input.
    fn single_line_scroll_offset(&self, bounds: Bounds<Pixels>, window: &Window) -> f32 {
        if !self.scroll_caret_into_view
            || self.masked
            || bounds.size.width <= px(0.0)
            || self.value.is_empty()
        {
            return 0.0;
        }
        let trailing_padding = if self.secret.is_some() {
            SECRET_EYE_INSET
        } else {
            SINGLE_LINE_PADDING_X
        };
        let viewport_width =
            (f32::from(bounds.size.width) - SINGLE_LINE_PADDING_X - trailing_padding).max(0.0);
        if viewport_width <= 0.0 {
            return 0.0;
        }
        let theme = crate::theme::snapshot();
        let (font, font_size) = Self::text_metrics(window);
        let shaped = shape_segment(
            &self.value,
            &font,
            font_size,
            Hsla::from(gpui::rgb(theme.text)),
            window,
        );
        let text_width = f32::from(shaped.x_for_index(self.value.len()));
        let caret_x = f32::from(shaped.x_for_index(floor_char_boundary(&self.value, self.caret)));
        single_line_horizontal_offset(
            text_width,
            caret_x,
            viewport_width,
            self.reveal_trailing_text,
        )
    }

    /// Map a pointer position inside the multi-line field to a byte offset.
    fn multiline_index_for_position(
        position: Point<Pixels>,
        bounds: Bounds<Pixels>,
        lines: &[VisualLine],
        value: &str,
        window: &Window,
    ) -> usize {
        let theme = crate::theme::snapshot();
        if bounds.size.width <= px(0.0) || lines.is_empty() {
            return 0;
        }
        let relative_y = f32::from(position.y - bounds.origin.y) - MULTILINE_PADDING_Y;
        let line_height = Self::line_height(window);
        let index = ((relative_y / line_height).floor().max(0.0) as usize).min(lines.len() - 1);
        let line = &lines[index];
        let (start, end) = (line.start, line.end);
        let text = &value[start..end];
        if text.is_empty() {
            return start;
        }
        let (font, font_size) = Self::text_metrics(window);
        let shaped = window.text_system().shape_line(
            text.to_string().into(),
            font_size,
            &[Self::run_for(text, font, Hsla::from(gpui::rgb(theme.text)))],
            None,
        );
        let x = f32::from(position.x - bounds.origin.x) - MULTILINE_PADDING_X;
        start + shaped.closest_index_for_x(px(x.max(0.0))).min(text.len())
    }

    fn lines_height(count: usize, line_height: f32) -> f32 {
        (count as f32 * line_height + 2.0 * MULTILINE_PADDING_Y).max(31.0)
    }

    /// Wrapped, shaped lines for the current value, plus the height they need.
    ///
    /// The renderer is called every frame, but the wrapping only changes when
    /// the value, the font, the colour or the field width does. Everything
    /// else reuses the cached shaping, and the returned `SharedString` lets
    /// the paint and click closures share the buffer instead of cloning it.
    fn shaped_lines(
        &mut self,
        window: &Window,
        focused: bool,
    ) -> (SharedString, Rc<Vec<VisualLine>>, f32) {
        let theme = crate::theme::snapshot();
        let width = (self.effective_wrap_width() - 2.0 * MULTILINE_PADDING_X).max(40.0);
        let line_height = Self::line_height(window);
        let (font, font_size) = Self::text_metrics(window);
        let color = if self.value.is_empty() && !focused {
            theme.faint
        } else {
            theme.text
        };
        let key = LineCacheKey {
            revision: self.value_revision,
            width: width.to_bits(),
            font_size: f32::from(font_size).to_bits(),
            color,
            font: font.clone(),
        };
        if let Some(cache) = self.line_cache.as_ref()
            && cache.key == key
        {
            return (
                cache.text.clone(),
                cache.lines.clone(),
                Self::lines_height(cache.lines.len(), line_height),
            );
        }
        let text: SharedString = self.value.clone().into();
        let lines = Rc::new(build_visual_lines(
            &text,
            &font,
            font_size,
            Hsla::from(gpui::rgb(color)),
            width,
            window,
        ));
        let height = Self::lines_height(lines.len(), line_height);
        self.line_cache = Some(LineCache {
            key,
            text: text.clone(),
            lines: lines.clone(),
        });
        (text, lines, height)
    }

    /// Move the caret one logical line up or down, keeping the character column.
    fn move_vertical(&mut self, up: bool, extend: bool) {
        let caret = floor_char_boundary(&self.value, self.caret);
        let line_start = self.value[..caret]
            .rfind('\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        let column = self.value[line_start..caret].chars().count();
        let target_start = if up {
            if line_start == 0 {
                return;
            }
            self.value[..line_start - 1]
                .rfind('\n')
                .map(|index| index + 1)
                .unwrap_or(0)
        } else {
            let line_end = self.value[caret..]
                .find('\n')
                .map(|offset| caret + offset)
                .unwrap_or(self.value.len());
            if line_end == self.value.len() {
                return;
            }
            line_end + 1
        };
        let target_end = self.value[target_start..]
            .find('\n')
            .map(|offset| target_start + offset)
            .unwrap_or(self.value.len());
        let target = self.value[target_start..target_end]
            .char_indices()
            .nth(column)
            .map(|(offset, _)| target_start + offset)
            .unwrap_or(target_end);
        self.set_caret(target, extend);
    }

    fn key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // While an IME composition is active, the composition handler owns the
        // text. Let Windows finish the candidate before normal key editing.
        if self.ime_composition_active && !self.is_composing() {
            // The IME ended without a final composition update (commonly a
            // cancelled Sogou popup); drop the stale ownership and edit.
            self.ime_composition_active = false;
            self.marked_range = None;
        }
        if self.is_composing() {
            return;
        }
        let keystroke = &event.keystroke;
        let shift = keystroke.modifiers.shift;
        if keystroke.modifiers.control || keystroke.modifiers.platform {
            match keystroke.key.as_str() {
                "a" => self.select_all(cx),
                "c" => {
                    if let Some(selection) = self.selection() {
                        let text = self.value[selection].to_string();
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                }
                "x" => {
                    if let Some(selection) = self.selection() {
                        let text = self.value[selection.clone()].to_string();
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        self.history.record(self.snapshot(), false);
                        self.replace_range(selection, "");
                        self.typing = false;
                    }
                }
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        // Single-line inputs flatten line breaks; the commit
                        // message preserves them.
                        let text = if self.multiline {
                            text.replace("\r\n", "\n").replace('\r', "\n")
                        } else {
                            text.replace(['\r', '\n'], " ")
                        };
                        self.insert(&text, false);
                    }
                }
                "z" if shift => {
                    self.redo_step();
                }
                "z" => {
                    self.undo_step();
                }
                "y" => {
                    self.redo_step();
                }
                _ => return,
            }
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if keystroke.modifiers.alt {
            return;
        }
        match keystroke.key.as_str() {
            "left" => {
                if !shift {
                    if let Some(selection) = self.selection() {
                        self.caret = selection.start;
                        self.anchor = None;
                        self.typing = false;
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                }
                let target = Self::prev_boundary(&self.value, self.caret);
                self.set_caret(target, shift);
            }
            "right" => {
                if !shift {
                    if let Some(selection) = self.selection() {
                        self.caret = selection.end;
                        self.anchor = None;
                        self.typing = false;
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                }
                let target = Self::next_boundary(&self.value, self.caret);
                self.set_caret(target, shift);
            }
            "up" if self.multiline => {
                self.move_vertical(true, shift);
            }
            "down" if self.multiline => {
                self.move_vertical(false, shift);
            }
            "home" => {
                if self.multiline {
                    let caret = floor_char_boundary(&self.value, self.caret);
                    let start = self.value[..caret]
                        .rfind('\n')
                        .map(|index| index + 1)
                        .unwrap_or(0);
                    self.set_caret(start, shift);
                } else {
                    self.set_caret(0, shift);
                }
            }
            "end" => {
                if self.multiline {
                    let caret = floor_char_boundary(&self.value, self.caret);
                    let end = self.value[caret..]
                        .find('\n')
                        .map(|offset| caret + offset)
                        .unwrap_or(self.value.len());
                    self.set_caret(end, shift);
                } else {
                    self.set_caret(self.value.len(), shift);
                }
            }
            "backspace" => {
                self.delete_backward();
            }
            "delete" => {
                self.delete_forward();
            }
            "enter" if self.multiline => {
                self.insert("\n", false);
            }
            "enter" | "tab" | "escape" => {
                // Leave navigation to the surrounding view.
                return;
            }
            _ => {
                // Printable characters arrive through WM_CHAR and the input
                // handler, which also handles IME composition.
                return;
            }
        }
        cx.notify();
        cx.stop_propagation();
    }
}

/// Break `text` at explicit newlines and at `width`, shaping each visual line.
///
/// A logical line that needs no wrapping reuses the layout it was measured
/// with, so unbroken lines are shaped once.
fn build_visual_lines(
    text: &str,
    font: &Font,
    font_size: Pixels,
    color: Hsla,
    width: f32,
    window: &Window,
) -> Vec<VisualLine> {
    let mut lines = Vec::new();
    let mut logical_start = 0;
    loop {
        let logical_end = text[logical_start..]
            .find('\n')
            .map(|offset| logical_start + offset)
            .unwrap_or(text.len());
        let logical = &text[logical_start..logical_end];
        if logical.is_empty() {
            lines.push(VisualLine {
                start: logical_start,
                end: logical_start,
                shaped: None,
            });
        } else {
            let shaped = shape_segment(logical, font, font_size, color, window);
            let mut segments = Vec::new();
            let mut segment_start = 0;
            let mut last_break = 0;
            for (offset, ch) in logical.char_indices() {
                let end = offset + ch.len_utf8();
                let used = shaped.x_for_index(end) - shaped.x_for_index(segment_start);
                if used > px(width) && offset > segment_start {
                    let cut = if last_break > segment_start {
                        last_break
                    } else {
                        offset
                    };
                    segments.push((segment_start, cut));
                    segment_start = cut;
                    last_break = cut;
                }
                if ch == ' ' || ch == '\t' {
                    last_break = end;
                }
            }
            segments.push((segment_start, logical.len()));
            if segments.len() == 1 {
                lines.push(VisualLine {
                    start: logical_start,
                    end: logical_end,
                    shaped: Some(shaped),
                });
            } else {
                for (start, end) in segments {
                    lines.push(VisualLine {
                        start: logical_start + start,
                        end: logical_start + end,
                        shaped: Some(shape_segment(
                            &logical[start..end],
                            font,
                            font_size,
                            color,
                            window,
                        )),
                    });
                }
            }
        }
        if logical_end == text.len() {
            break;
        }
        logical_start = logical_end + 1;
    }
    lines
}

fn shape_segment(
    text: &str,
    font: &Font,
    font_size: Pixels,
    color: Hsla,
    window: &Window,
) -> ShapedLine {
    window.text_system().shape_line(
        text.to_string().into(),
        font_size,
        &[TextField::run_for(text, font.clone(), color)],
        None,
    )
}

/// Left inset for a single-line value. The caret must stay inside the viewport;
/// an initial inline rename that left a suffix unselected instead pins the
/// value's end to the right edge, so the extension stays visible.
fn single_line_horizontal_offset(
    text_width: f32,
    caret_x: f32,
    viewport_width: f32,
    reveal_trailing_text: bool,
) -> f32 {
    if viewport_width <= 0.0 {
        return 0.0;
    }
    let caret_offset = (caret_x - viewport_width).max(0.0);
    if reveal_trailing_text {
        (text_width - viewport_width).max(caret_offset)
    } else {
        caret_offset
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn utf16_to_byte(text: &str, offset: usize) -> usize {
    let mut utf16 = 0;
    for (byte, ch) in text.char_indices() {
        if utf16 >= offset {
            return byte;
        }
        utf16 += ch.len_utf16();
        if utf16 > offset {
            return byte;
        }
    }
    text.len()
}

fn floor_char_boundary(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn byte_to_utf16(text: &str, offset: usize) -> usize {
    utf16_len(&text[..floor_char_boundary(text, offset)])
}

fn text_span(color: u32, text: &str) -> gpui::AnyElement {
    div()
        .text_color(gpui::rgb(color))
        .child(text.to_string())
        .into_any_element()
}

impl TextField {
    fn render_multiline(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = crate::theme::snapshot();
        let focused = self.focus.is_focused(window);
        let empty = self.value.is_empty();
        let (value, lines, height) = self.shaped_lines(window, focused);
        let placeholder = self.placeholder.clone();
        let selection = self.selection();
        let caret = self.caret;
        let bounds_cell = self.bounds.clone();
        let width_hint = self.width_hint.clone();
        let focus = self.focus.clone();
        let entity = cx.entity();
        let (font, font_size) = Self::text_metrics(window);
        let line_height = Self::line_height(window);
        let caret_height = px(line_height * 0.8);
        let text_color = Hsla::from(gpui::rgb(if empty && !focused {
            theme.faint
        } else {
            theme.text
        }));
        let selection_color = Self::selection_background();
        let caret_color = Hsla::from(gpui::rgb(theme.accent));
        let lines_for_click = lines.clone();
        let value_for_click = value.clone();
        let lines_for_drag = lines.clone();
        let value_for_drag = value.clone();
        let lines_for_paint = lines;

        div()
            .relative()
            .h(px(height))
            .w_full()
            .text_sm()
            .rounded(px(theme.metrics().radius_md))
            .bg(gpui::rgb(theme.input_bg))
            .border(px(theme.metrics().border_width))
            .border_color(gpui::rgb(if focused {
                theme.accent
            } else {
                theme.border_strong
            }))
            .when(focused, |this| this.shadow(material::focus_ring(&theme)))
            .cursor(CursorStyle::IBeam)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    let index = Self::multiline_index_for_position(
                        event.position,
                        this.bounds.get(),
                        &lines_for_click,
                        &value_for_click,
                        window,
                    );
                    this.selecting = true;
                    this.set_caret(index, event.modifiers.shift);
                    cx.notify();
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, window, cx| {
                    if !this.selecting {
                        return;
                    }
                    let index = Self::multiline_index_for_position(
                        event.position,
                        this.bounds.get(),
                        &lines_for_drag,
                        &value_for_drag,
                        window,
                    );
                    this.set_caret(index, true);
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.selecting {
                        this.selecting = false;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.selecting {
                        this.selecting = false;
                        cx.notify();
                    }
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_cell.set(bounds);
                    },
                    move |bounds, (), window, cx| {
                        let width = f32::from(bounds.size.width);
                        if width > 0.0 && (width_hint.get() - width).abs() > 0.5 {
                            width_hint.set(width);
                            // This frame wrapped at the previous width; ask for
                            // one more frame now that the real width is known.
                            let entity = entity.clone();
                            window.on_next_frame(move |_, cx| {
                                let _ = entity.update(cx, |_, cx| cx.notify());
                            });
                        }
                        let origin = point(
                            bounds.origin.x + px(MULTILINE_PADDING_X),
                            bounds.origin.y + px(MULTILINE_PADDING_Y),
                        );
                        let mut y = origin.y;
                        let mut caret_drawn = false;
                        for line in lines_for_paint.iter() {
                            let (start, end) = (line.start, line.end);
                            let shaped = line.shaped.as_ref();
                            if let Some(selection) = selection.as_ref() {
                                let from = selection.start.max(start);
                                let to = selection.end.min(end);
                                if from < to {
                                    let x0 = shaped
                                        .map(|line| line.x_for_index(from - start))
                                        .unwrap_or(px(0.0));
                                    let x1 = shaped
                                        .map(|line| line.x_for_index(to - start))
                                        .unwrap_or(px(0.0));
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(origin.x + x0, y + px(2.0)),
                                            size(x1 - x0, caret_height),
                                        ),
                                        selection_color,
                                    ));
                                }
                            }
                            if let Some(shaped) = shaped {
                                let _ = shaped.paint(
                                    point(origin.x, y),
                                    px(line_height),
                                    TextAlign::Left,
                                    None,
                                    window,
                                    cx,
                                );
                            }
                            let ends_at_line_break =
                                end == value.len() || value[end..].starts_with('\n');
                            if focused
                                && !caret_drawn
                                && caret >= start
                                && (caret < end || (caret == end && ends_at_line_break))
                            {
                                let x = shaped
                                    .map(|line| line.x_for_index(caret - start))
                                    .unwrap_or(px(0.0));
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(origin.x + x, y + px(2.0)),
                                        size(px(2.0), caret_height),
                                    ),
                                    caret_color,
                                ));
                                caret_drawn = true;
                            }
                            y += px(line_height);
                        }
                        if empty && !focused {
                            let shaped = window.text_system().shape_line(
                                placeholder.clone(),
                                font_size,
                                &[Self::run_for(
                                    placeholder.as_ref(),
                                    font.clone(),
                                    text_color,
                                )],
                                None,
                            );
                            let _ = shaped.paint(
                                point(origin.x, origin.y),
                                px(line_height),
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                        }
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, entity.clone()),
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
}

impl EntityInputHandler for TextField {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let start = utf16_to_byte(&self.value, range_utf16.start);
        let end = utf16_to_byte(&self.value, range_utf16.end).max(start);
        *adjusted_range = Some(range_utf16);
        Some(self.value[start..end].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let caret = floor_char_boundary(&self.value, self.caret);
        let Some(selection) = self.selection() else {
            let caret = byte_to_utf16(&self.value, caret);
            return Some(UTF16Selection {
                range: caret..caret,
                reversed: false,
            });
        };
        Some(UTF16Selection {
            range: byte_to_utf16(&self.value, selection.start)
                ..byte_to_utf16(&self.value, selection.end),
            reversed: caret == selection.start,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        if !self.is_composing() {
            return None;
        }
        if let Some(range) = self.marked_range.as_ref() {
            Some(byte_to_utf16(&self.value, range.start)..byte_to_utf16(&self.value, range.end))
        } else {
            let caret = byte_to_utf16(&self.value, floor_char_boundary(&self.value, self.caret));
            Some(caret..caret)
        }
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        self.ime_composition_active = false;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let marked = self.marked_range.take();
        let composing = marked.is_some();
        let platform_character = range_utf16.is_none();
        let input_was_empty = text.is_empty();
        let text = filter_input_text(text, self.ascii_only);
        if !input_was_empty && text.is_empty() {
            // A rejected IME commit still has to discard its marked preedit.
            if let Some(marked) = marked {
                self.replace_range(marked, "");
            }
            self.ime_composition_active = false;
            cx.notify();
            return;
        }
        let range = range_utf16
            .map(|range| {
                utf16_to_byte(&self.value, range.start)..utf16_to_byte(&self.value, range.end)
            })
            .or(marked)
            .or_else(|| self.selection())
            .unwrap_or(self.caret..self.caret);
        // A composition is committed here; its pre-composition snapshot was
        // already taken by the first `replace_and_mark_text_in_range`.
        if !composing {
            let typed = platform_character && range.is_empty() && text.chars().count() == 1;
            self.history.record(self.snapshot(), typed && self.typing);
            self.typing = typed;
        }
        self.replace_range(range, &text);
        self.ime_composition_active = false;
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ime_composition_active && !self.is_composing() {
            // A new composition began after the previous one ended without a
            // final update; its marked range belongs to the old one.
            self.marked_range = None;
        }
        let marked = self.marked_range.take();
        let starting = marked.is_none();
        let new_text = filter_input_text(new_text, self.ascii_only);
        if new_text.is_empty() {
            // Invalid candidates never enter the value. If a valid preedit
            // preceded them, remove that preedit without touching a selection.
            if let Some(marked) = marked {
                self.replace_range(marked, "");
            }
            if !self.is_composing() {
                self.ime_generation = crate::platform::ime_composition_generation();
            }
            self.ime_composition_active = true;
            self.marked_range = None;
            self.typing = false;
            cx.notify();
            return;
        }
        let range = range_utf16
            .map(|range| {
                utf16_to_byte(&self.value, range.start)..utf16_to_byte(&self.value, range.end)
            })
            .or(marked)
            .or_else(|| self.selection())
            .unwrap_or(self.caret..self.caret);
        // Only the first update of a composition records history: the rest are
        // intermediate spellings of the same word.
        if starting {
            self.history.record(self.snapshot(), false);
        }
        let end = self.replace_range(range.clone(), &new_text);
        if !self.is_composing() {
            // First update of this composition: record the generation the IME
            // will bump when it ends.
            self.ime_generation = crate::platform::ime_composition_generation();
        }
        self.ime_composition_active = true;
        self.marked_range = Some(range.start..end);
        self.typing = false;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(byte_to_utf16(&self.value, self.caret))
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = crate::theme::snapshot();
        // Masked values keep the single-line renderer so the bullets never
        // wrap; compact inline editors stay single-line so their list row
        // height does not change. A secret field also stays single-line when
        // revealed: the value must not reflow into wrapped lines, and the eye
        // must not move between states.
        if self.multiline || (self.wrap && !self.masked && self.secret.is_none()) {
            return self.render_multiline(window, cx);
        }
        let focused = self.focus.is_focused(window);
        let empty = self.value.is_empty();
        let composing = self.marked_range.is_some();
        let color = if empty && !focused {
            theme.faint
        } else {
            theme.text
        };
        let caret = || {
            div()
                .w(px(2.0))
                .h(px(15.0))
                .flex_shrink_0()
                .bg(gpui::rgb(theme.accent))
                .into_any_element()
        };

        let mut content = div().flex().items_center().text_sm();
        if self.masked {
            // Never reveal a password, even when it is selected: the selection
            // is painted on the bullets, not on the underlying characters.
            let total = self.value.chars().count();
            match (focused, self.selection()) {
                (true, Some(selection)) => {
                    let start = self.value[..selection.start].chars().count();
                    let end = self.value[..selection.end].chars().count();
                    let caret_at_start = self.caret <= selection.start;
                    content = content.child(text_span(color, &"•".repeat(start)));
                    if caret_at_start {
                        content = content.child(caret());
                    }
                    content = content.child(
                        div()
                            .bg(Self::selection_background())
                            .child(text_span(color, &"•".repeat(end - start))),
                    );
                    if !caret_at_start {
                        content = content.child(caret());
                    }
                    content = content.child(text_span(color, &"•".repeat(total - end)));
                }
                (true, None) => {
                    content = content
                        .child(text_span(color, &"•".repeat(total)))
                        .child(caret());
                }
                _ => {
                    content = content.child(text_span(color, &"•".repeat(total)));
                }
            }
        } else if self.value.is_empty() {
            if focused {
                content = content.child(caret());
            } else {
                content = content.child(text_span(color, &self.placeholder));
            }
        } else if focused {
            match self.selection() {
                Some(selection) => {
                    let caret_at_start = self.caret <= selection.start;
                    content = content.child(text_span(color, &self.value[..selection.start]));
                    if caret_at_start {
                        content = content.child(caret());
                    }
                    content = content.child(
                        div()
                            .bg(Self::selection_background())
                            .text_color(gpui::rgb(theme.text))
                            .child(self.value[selection.clone()].to_string()),
                    );
                    if !caret_at_start {
                        content = content.child(caret());
                    }
                    content = content.child(text_span(color, &self.value[selection.end..]));
                }
                None => {
                    let caret_byte = floor_char_boundary(&self.value, self.caret);
                    content = content
                        .child(text_span(color, &self.value[..caret_byte]))
                        .child(caret())
                        .child(text_span(color, &self.value[caret_byte..]));
                }
            }
        } else {
            content = content.child(text_span(color, &self.value));
        }
        if composing {
            content = content.underline();
        }
        let scroll_offset = self.single_line_scroll_offset(self.bounds.get(), window);
        content = content
            .flex_shrink_0()
            .whitespace_nowrap()
            .relative()
            .left(px(-scroll_offset));
        let empty_value = self.value.is_empty() && !focused;
        let focus = self.focus.clone();
        let entity = cx.entity();
        let bounds_cell = self.bounds.clone();
        let width_hint = self.width_hint.clone();
        let revealing = self.secret.is_some();
        let eye = if revealing {
            Some(self.secret_eye(cx))
        } else {
            None
        };

        div()
            .relative()
            .w_full()
            .min_w(px(0.0))
            .h(px(self.height))
            .pl(px(SINGLE_LINE_PADDING_X))
            .pr(px(if revealing {
                SECRET_EYE_INSET
            } else {
                SINGLE_LINE_PADDING_X
            }))
            .flex()
            .items_center()
            .rounded(px(theme.metrics().radius_md))
            .bg(gpui::rgb(theme.input_bg))
            .border(px(theme.metrics().border_width))
            .border_color(gpui::rgb(if focused {
                theme.accent
            } else {
                theme.border_strong
            }))
            .when(focused, |this| this.shadow(material::focus_ring(&theme)))
            .cursor(CursorStyle::IBeam)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    let masked = this.masked;
                    let index = this.index_for_position(event.position, masked, window);
                    this.selecting = true;
                    this.set_caret(index, event.modifiers.shift);
                    cx.notify();
                }),
            )
            .on_mouse_move(
                cx.listener(|this, event: &gpui::MouseMoveEvent, window, cx| {
                    if !this.selecting {
                        return;
                    }
                    let masked = this.masked;
                    let index = this.index_for_position(event.position, masked, window);
                    this.set_caret(index, true);
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.selecting {
                        this.selecting = false;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.selecting {
                        this.selecting = false;
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .items_center()
                    .when(empty_value, |this| this.text_color(gpui::rgb(theme.faint)))
                    .child(content),
            )
            .child(
                canvas(
                    move |bounds, _, _| bounds_cell.set(bounds),
                    move |bounds, (), window, cx| {
                        let width = f32::from(bounds.size.width);
                        if width > 0.0 && (width_hint.get() - width).abs() > 0.5 {
                            width_hint.set(width);
                            let entity = entity.clone();
                            window.on_next_frame(move |_, cx| {
                                let _ = entity.update(cx, |_, cx| cx.notify());
                            });
                        }
                        window.handle_input(
                            &focus,
                            ElementInputHandler::new(bounds, entity.clone()),
                            cx,
                        );
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .children(eye)
            .into_any_element()
    }
}

/// Whether the IME still owns input. An empty preedit stays composing until
/// the platform says the composition ended (`WM_IME_ENDCOMPOSITION`, which
/// bumps the generation) or a commit/unmark clears the flag.
fn ime_is_composing(active: bool, generation: u64, current: u64) -> bool {
    active && generation == current
}

fn filter_input_text(text: &str, ascii_only: bool) -> Cow<'_, str> {
    if ascii_only && !text.is_ascii() {
        Cow::Owned(text.chars().filter(char::is_ascii).collect())
    } else {
        Cow::Borrowed(text)
    }
}

impl TextField {
    /// The reveal eye of a secret field, painted inside the trailing edge.
    ///
    /// It stops the field's own mouse-down from moving the caret, and flips the
    /// mask here: the field already owns `masked`, so no caller has to keep a
    /// sibling toggle in sync with it.
    fn secret_eye(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = crate::theme::snapshot();
        let masked = self.masked;
        let color = if masked { theme.muted } else { theme.accent };
        let tooltip = self.secret.clone().unwrap_or_default();

        let eye = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| paint_reveal_eye(bounds, color, masked, window),
        )
        .w(px(SECRET_EYE_WIDTH))
        .h(px(SECRET_EYE_HEIGHT));

        div()
            .absolute()
            .right(px(0.0))
            .top_0()
            .bottom_0()
            .w(px(SECRET_EYE_SLOT))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("text-field-secret-eye")
                    .size(px(SECRET_EYE_PILL))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(theme.metrics().radius_sm))
                    .cursor_pointer()
                    .hover(|style| style.bg(gpui::rgb(theme.hover)))
                    .tooltip({
                        let theme = theme.clone();
                        move |_window, cx| {
                            cx.new(|_| TextTooltip::new(theme.clone(), vec![tooltip.to_string()]))
                                .into()
                        }
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _event, _window, cx| {
                            this.set_masked(!this.masked, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(eye),
            )
            .into_any_element()
    }
}

/// Paints the reveal eye into `bounds`.
///
/// The lids are two cubic curves closed into an almond, the pupil is a filled
/// circle, and a slash marks the masked state. Vector paths rather than a
/// glyph: an emoji eye ignores the theme colour, and an axis-aligned ellipse
/// reads as a squashed lens instead of an eye.
fn paint_reveal_eye(bounds: Bounds<Pixels>, color: u32, masked: bool, window: &mut Window) {
    let origin = bounds.origin;
    let w: f32 = bounds.size.width.into();
    let h: f32 = bounds.size.height.into();
    let left = point(origin.x + px(w * 0.09), origin.y + px(h * 0.5));
    let right = point(origin.x + px(w * 0.91), origin.y + px(h * 0.5));
    let top = origin.y + px(h * 0.117);
    let bottom = origin.y + px(h * 0.883);
    let ctrl_left = origin.x + px(w * 0.339);
    let ctrl_right = origin.x + px(w * 0.661);

    let mut lids = PathBuilder::stroke(px(1.2));
    lids.move_to(left);
    lids.cubic_bezier_to(right, point(ctrl_left, top), point(ctrl_right, top));
    lids.cubic_bezier_to(left, point(ctrl_right, bottom), point(ctrl_left, bottom));
    lids.close();
    if masked {
        lids.move_to(point(origin.x + px(w * 0.21), origin.y + px(h * 0.87)));
        lids.line_to(point(origin.x + px(w * 0.79), origin.y + px(h * 0.13)));
    }
    if let Ok(path) = lids.build() {
        window.paint_path(path, gpui::rgb(color));
    }

    let radius = h * 0.15;
    let pupil = Bounds::new(
        point(
            origin.x + px(w * 0.5 - radius),
            origin.y + px(h * 0.5 - radius),
        ),
        size(px(radius * 2.0), px(radius * 2.0)),
    );
    window.paint_quad(fill(pupil, gpui::rgb(color)).corner_radii(px(radius)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundaries_walk_characters_not_bytes() {
        let text = "a中b";
        assert_eq!(TextField::prev_boundary(text, text.len()), "a中".len());
        assert_eq!(TextField::prev_boundary(text, "a".len()), 0);
        assert_eq!(TextField::next_boundary(text, 0), 1);
        assert_eq!(TextField::next_boundary(text, 1), "a中".len());
        assert_eq!(TextField::next_boundary(text, text.len()), text.len());
    }

    #[test]
    fn utf16_offsets_round_trip() {
        let text = "a中b";
        assert_eq!(utf16_to_byte(text, 0), 0);
        assert_eq!(utf16_to_byte(text, 1), 1);
        assert_eq!(utf16_to_byte(text, 2), 4);
        assert_eq!(byte_to_utf16(text, 4), 2);
    }

    #[test]
    fn an_empty_ime_preedit_remains_active_until_the_ime_ends() {
        assert!(
            ime_is_composing(true, 4, 4),
            "an empty preedit is still the IME's"
        );
        assert!(
            !ime_is_composing(true, 4, 5),
            "WM_IME_ENDCOMPOSITION ends it"
        );
        assert!(!ime_is_composing(false, 4, 4), "no composition to own");
    }

    #[test]
    fn ascii_only_input_rejects_chinese_from_all_text_sources() {
        assert_eq!(filter_input_text("pass中文word!123", true), "password!123");
        assert_eq!(filter_input_text("中文", true), "");
        assert_eq!(filter_input_text("pass中文word", false), "pass中文word");
    }

    #[test]
    fn an_initial_rename_scrolls_to_the_trailing_text() {
        // A rename that leaves the extension unselected pins the value's end to
        // the right edge (140 - 100 = 40), even though the caret sits inside
        // the viewport. Ordinary caret following still applies afterwards.
        assert_eq!(
            single_line_horizontal_offset(140.0, 90.0, 100.0, true),
            40.0
        );
        assert_eq!(
            single_line_horizontal_offset(140.0, 90.0, 100.0, false),
            0.0
        );
        assert_eq!(
            single_line_horizontal_offset(140.0, 130.0, 100.0, false),
            30.0
        );
    }

    fn snapshot(value: &str, caret: usize) -> EditSnapshot {
        EditSnapshot {
            value: value.to_string(),
            caret,
            anchor: None,
        }
    }

    #[test]
    fn history_undoes_a_typing_run_in_one_step() {
        let mut history = EditHistory::default();
        // Typing "abc" into an empty field: only the first key pushes a step.
        history.record(snapshot("", 0), false);
        history.record(snapshot("a", 1), true);
        history.record(snapshot("ab", 2), true);
        assert_eq!(history.undo.len(), 1);
        assert_eq!(history.undo(snapshot("abc", 3)), Some(snapshot("", 0)));
        assert_eq!(history.redo(snapshot("", 0)), Some(snapshot("abc", 3)));
    }

    #[test]
    fn history_starts_a_new_step_after_a_break() {
        let mut history = EditHistory::default();
        history.record(snapshot("", 0), false);
        history.record(snapshot("a", 1), true);
        // The caret moved (or a whole word was pasted), so this is its own step.
        history.record(snapshot("ab", 2), false);
        assert_eq!(history.undo.len(), 2);
        assert_eq!(history.undo(snapshot("abc", 3)), Some(snapshot("ab", 2)));
        assert_eq!(history.undo(snapshot("ab", 2)), Some(snapshot("", 0)));
    }

    #[test]
    fn history_drops_redo_after_a_new_edit() {
        let mut history = EditHistory::default();
        history.record(snapshot("", 0), false);
        history.record(snapshot("a", 1), false);
        assert_eq!(history.undo(snapshot("ab", 2)), Some(snapshot("a", 1)));
        assert_eq!(history.redo.len(), 1);
        history.record(snapshot("a", 1), false);
        assert!(history.redo.is_empty());
    }

    #[test]
    fn history_is_bounded() {
        let mut history = EditHistory::default();
        for index in 0..(MAX_HISTORY + 20) {
            history.record(snapshot(&format!("value{index}"), index), false);
        }
        assert_eq!(history.undo.len(), MAX_HISTORY);
    }
}
