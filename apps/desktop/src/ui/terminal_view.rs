//! A terminal pane view: owns the session handle, consumes frames, and routes
//! keyboard, wheel and clipboard events to the session actor.

use std::ops::Range;
use std::sync::{Arc, LazyLock, Mutex};

use cob_agent::SessionMeta;
use cob_session::{SessionEvent, SessionHandle};
use cob_term::{Frame, Key, Modifiers, MouseKind, Palette, encode_key, encode_mouse, encode_paste};
use gpui::prelude::*;
use gpui::{
    Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, EntityInputHandler,
    FocusHandle, Font, KeyDownEvent, MouseButton, Pixels, Point, Render, ScrollDelta,
    UTF16Selection, Window, canvas, div, px,
};
use regex::Regex;

static LINK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s<>()\[\]{}"']+"#).expect("url regex"));

use crate::theme;
use crate::ui::terminal::{Selection, TerminalElement, metrics};

pub struct TerminalView {
    pub session: Arc<SessionHandle>,
    pub frame: Option<Arc<Frame>>,
    pub focus_handle: FocusHandle,
    pub font_size: f32,
    last_size: Arc<Mutex<(u16, u16)>>,
    pub exit: Option<Option<i32>>,
    pub error: Option<String>,
    pub meta: SessionMeta,
    pub selection: Option<Selection>,
    selecting: bool,
    /// The click only focused an inactive pane; it must not also move the
    /// shell caret (the first click in a window only focuses).
    suppress_click_move: bool,
    bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    search_open: bool,
    search_query: String,
    search_matches: Vec<Selection>,
    search_index: usize,
    ime_composing: bool,
}

impl TerminalView {
    pub fn new(session: Arc<SessionHandle>, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let meta = session.meta();

        let frames = session.frames().clone();
        let wake = session.wake().clone();
        cx.spawn(async move |this, cx| {
            while wake.recv().await.is_ok() {
                let frame = frames.take();
                let result = this.update(cx, |this, cx| {
                    if let Some(frame) = frame {
                        this.frame = Some(frame);
                    }
                    cx.notify();
                });
                if result.is_err() {
                    break;
                }
            }
        })
        .detach();

        let events = session.events().clone();
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let result = this.update(cx, |this, cx| {
                    match event {
                        SessionEvent::Exited { code } => this.exit = Some(code),
                        SessionEvent::Error(message) => this.error = Some(message),
                        SessionEvent::Clipboard(text) => {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                        SessionEvent::Meta(meta) => this.meta = meta,
                        SessionEvent::Title(_) | SessionEvent::Bell => {}
                    }
                    cx.notify();
                });
                if result.is_err() {
                    break;
                }
            }
        })
        .detach();

        Self {
            session,
            frame: None,
            focus_handle,
            font_size: 14.0,
            last_size: Arc::new(Mutex::new((0, 0))),
            exit: None,
            error: None,
            meta,
            selection: None,
            selecting: false,
            suppress_click_move: false,
            bounds: Arc::new(Mutex::new(None)),
            search_open: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_index: 0,
            ime_composing: false,
        }
    }

    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus_handle);
    }

    pub fn palette(&self) -> Palette {
        theme::terminal_palette()
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // Auto-repeat events must be forwarded: Windows marks every repeat of a
        // held key with `is_held`, and control keys such as Backspace and the
        // arrows never reach the text input path, so dropping them would make
        // the terminal ignore key repeat entirely. Printable characters still
        // fall through to WM_CHAR below, so repeats are not inserted twice.
        if self.ime_composing {
            return;
        }
        let keystroke = &event.keystroke;
        let mods = Modifiers {
            shift: keystroke.modifiers.shift,
            ctrl: keystroke.modifiers.control,
            alt: keystroke.modifiers.alt,
            meta: keystroke.modifiers.platform,
        };

        // App-level shortcuts fire once per press: repeats of a held chord must
        // not toggle search or paste again, nor fall through to the shell as
        // control characters.
        let copy_chord = (mods.ctrl && mods.shift) || (cfg!(target_os = "macos") && mods.meta);
        if event.is_held {
            let shortcut = (mods.ctrl && !mods.shift && keystroke.key == "f")
                || (copy_chord && matches!(keystroke.key.as_str(), "c" | "v"))
                || (mods.shift && keystroke.key == "insert");
            if shortcut {
                cx.stop_propagation();
                return;
            }
        }

        // Clipboard shortcuts are app-level, not terminal input.
        if mods.ctrl && !mods.shift && keystroke.key == "f" {
            if self.search_open {
                self.close_search(cx);
            } else {
                self.open_search(cx);
            }
            cx.stop_propagation();
            return;
        }
        if self.search_open {
            match keystroke.key.as_str() {
                "escape" => self.close_search(cx),
                "enter" => {
                    self.step_search(!mods.shift);
                    cx.notify();
                }
                "backspace" => {
                    self.search_query.pop();
                    self.update_search();
                    cx.notify();
                }
                _ => {
                    // Committed characters arrive through the input handler.
                }
            }
            cx.stop_propagation();
            return;
        }

        if copy_chord {
            match keystroke.key.as_str() {
                "c" => {
                    self.copy_visible(cx);
                    cx.stop_propagation();
                    return;
                }
                "v" => {
                    self.paste_clipboard(cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }
        if mods.shift && keystroke.key == "insert" {
            self.paste_clipboard(cx);
            cx.stop_propagation();
            return;
        }

        // Printable text is delivered through WM_CHAR and the input handler so
        // IME commits and plain typing follow the same path.
        if !mods.ctrl && !mods.alt && !mods.meta {
            if let Some(text) = &keystroke.key_char {
                if text.chars().count() == 1
                    && text.chars().next().is_some_and(|ch| !ch.is_control())
                {
                    return;
                }
            }
        }

        let (key, mods) = match translate_key(keystroke) {
            Some(value) => value,
            None => return,
        };
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if let Some(bytes) = encode_key(key, mods, modes) {
            self.session.write(bytes);
            self.selection = None;
            cx.notify();
        }
        cx.stop_propagation();
    }

    fn copy_visible(&mut self, cx: &mut Context<Self>) {
        if let Some(frame) = &self.frame {
            let text = self
                .selection
                .and_then(|selection| selected_text(frame, selection))
                .unwrap_or_else(|| frame.visible_text());
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        if self.selection.take().is_some() {
            cx.notify();
        }
    }

    /// Copy-on-select: finishing a mouse drag puts the selected text on the
    /// clipboard, matching the default behaviour of native terminal panes.
    /// A plain click selects one cell and leaves the clipboard untouched.
    fn copy_selection(&self, cx: &mut Context<Self>) {
        let Some(frame) = self.frame.as_deref() else {
            return;
        };
        if let Some(text) = copyable_selection_text(frame, self.selection) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste_clipboard(&self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.write_paste(&text);
        }
    }

    fn write_paste(&self, text: &str) {
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        self.session.write(encode_paste(text, modes));
    }

    fn open_search(&mut self, cx: &mut Context<Self>) {
        self.search_open = true;
        self.search_query.clear();
        self.search_matches.clear();
        self.search_index = 0;
        self.selection = None;
        cx.notify();
    }

    fn close_search(&mut self, cx: &mut Context<Self>) {
        self.search_open = false;
        self.search_query.clear();
        self.search_matches.clear();
        cx.notify();
    }

    fn update_search(&mut self) {
        self.search_matches.clear();
        self.search_index = 0;
        if self.search_query.is_empty() {
            self.selection = None;
            return;
        }
        let Some(frame) = self.frame.as_ref() else {
            return;
        };
        // The lowercased text is built one character at a time so every byte can
        // be mapped back to the grid column it came from. Byte offsets in a
        // whole-string `to_lowercase()` do not line up with the original (and
        // advancing by a character count would step into the middle of a
        // multi-byte character, which panics on the next slice).
        let needle: String = self
            .search_query
            .chars()
            .flat_map(char::to_lowercase)
            .collect();
        if needle.is_empty() {
            self.selection = None;
            return;
        }
        self.search_matches = search_matches_in_frame(frame, &needle);
        if self.search_matches.is_empty() {
            self.selection = None;
        } else {
            self.selection = Some(self.search_matches[0]);
        }
    }

    fn step_search(&mut self, forward: bool) {
        if self.search_matches.is_empty() {
            return;
        }
        if forward {
            self.search_index = (self.search_index + 1) % self.search_matches.len();
        } else {
            self.search_index =
                (self.search_index + self.search_matches.len() - 1) % self.search_matches.len();
        }
        self.selection = Some(self.search_matches[self.search_index]);
    }

    /// Cell under the pointer plus which half of it was hit. The half matters
    /// for click-to-position: the caret goes before a character when its left
    /// half is clicked and after it when the right half is clicked.
    fn hit_cell(
        &self,
        position: gpui::Point<Pixels>,
        window: &Window,
    ) -> Option<(usize, usize, bool)> {
        let bounds = (*self.bounds.lock().unwrap())?;
        let (cell_width, line_height) = metrics(
            window,
            &gpui::font(terminal_font_family()),
            px(self.font_size),
        );
        let x = position.x - bounds.origin.x;
        let y = position.y - bounds.origin.y;
        if x < px(0.0) || y < px(0.0) {
            return None;
        }
        let col = (x / cell_width).floor() as usize;
        let row = (y / line_height).floor() as usize;
        let frame = self.frame.as_ref()?;
        if col >= frame.cols as usize || row >= frame.rows as usize {
            return None;
        }
        let right_half = (x - cell_width * col as f32) * 2.0 > cell_width;
        Some((row, col, right_half))
    }

    fn cell_at(&self, position: gpui::Point<Pixels>, window: &Window) -> Option<(usize, usize)> {
        self.hit_cell(position, window)
            .map(|(row, col, _)| (row, col))
    }

    /// Move the shell's own line editor caret to a clicked cell by sending it
    /// the arrow-key presses it already understands. This is what makes
    /// "click inside the command I just typed" work for PowerShell, bash, zsh,
    /// cmd and anything else with a readline-style editor; a shell is free to
    /// clamp the motion at the start/end of its buffer.
    fn move_caret_to(&mut self, row: usize, col: usize, right_half: bool) -> bool {
        let Some(frame) = self.frame.as_deref() else {
            return false;
        };
        let Some((forward, steps)) = caret_move(frame, row, col, right_half) else {
            return false;
        };
        let key = if forward { Key::Right } else { Key::Left };
        let Some(arrow) = encode_key(key, Modifiers::NONE, frame.modes) else {
            return false;
        };
        let mut bytes = Vec::with_capacity(arrow.len() * steps);
        for _ in 0..steps {
            bytes.extend_from_slice(&arrow);
        }
        self.session.write(bytes);
        true
    }

    fn on_mouse_down(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.suppress_click_move = !self.focus_handle.is_focused(window);
        window.focus(&self.focus_handle);
        self.session.focus(true);
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        let Some((row, col)) = self.cell_at(event.position, window) else {
            return;
        };
        if event.modifiers.control || event.modifiers.platform {
            if let Some(url) = self
                .frame
                .as_ref()
                .and_then(|frame| link_at(frame, row, col))
            {
                cx.open_url(&url);
                return;
            }
        }
        if modes.mouse_reporting {
            if let Some(button) = translate_mouse_button(event.button) {
                if let Some(bytes) =
                    encode_mouse(button, MouseKind::Press, col as u16, row as u16, modes)
                {
                    self.session.write(bytes);
                }
            }
            self.selecting = false;
            return;
        }
        self.selection = Some(Selection {
            start: (row, col),
            end: (row, col),
        });
        self.selecting = true;
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if modes.mouse_reporting {
            if let Some(button) = event.pressed_button.and_then(translate_mouse_button) {
                if let Some((row, col)) = self.cell_at(event.position, window) {
                    if let Some(bytes) =
                        encode_mouse(button, MouseKind::Drag, col as u16, row as u16, modes)
                    {
                        self.session.write(bytes);
                    }
                }
            }
            return;
        }
        if !self.selecting {
            return;
        }
        if let Some((row, col)) = self.cell_at(event.position, window) {
            if let Some(selection) = self.selection.as_mut() {
                selection.end = (row, col);
                cx.notify();
            }
        }
    }

    fn on_mouse_up(
        &mut self,
        event: &gpui::MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        let was_selecting = self.selecting;
        let single_cell = self
            .selection
            .is_some_and(|selection| selection.start == selection.end);
        if modes.mouse_reporting {
            if let Some(button) = translate_mouse_button(event.button) {
                if let Some((row, col)) = self.cell_at(event.position, window) {
                    if let Some(bytes) =
                        encode_mouse(button, MouseKind::Release, col as u16, row as u16, modes)
                    {
                        self.session.write(bytes);
                    }
                }
            }
            self.selecting = false;
            self.suppress_click_move = false;
            return;
        }
        self.selecting = false;
        if was_selecting {
            self.copy_selection(cx);
        }
        // A plain click inside the input line places the shell caret where the
        // click landed. Drags (selections) and focus-only clicks stay inert.
        let click_moved = was_selecting
            && single_cell
            && event.click_count == 1
            && !event.modifiers.control
            && !event.modifiers.alt
            && !event.modifiers.shift
            && !event.modifiers.platform
            && !self.suppress_click_move
            && !self.search_open
            && !self.ime_composing
            && self.exit.is_none();
        self.suppress_click_move = false;
        if click_moved {
            if let Some((row, col, right_half)) = self.hit_cell(event.position, window) {
                self.move_caret_to(row, col, right_half);
            }
        }
        // The copy is done; drop the highlight so the terminal looks clean.
        if self.selection.take().is_some() {
            cx.notify();
        }
    }

    /// A drag may end outside the pane (over the sidebar, the dock or even
    /// another window). The regular mouse-up listener only runs while the pane
    /// is hovered, so finish the selection here as well.
    fn on_mouse_up_out(
        &mut self,
        _event: &gpui::MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.suppress_click_move = false;
        if !self.selecting {
            return;
        }
        self.selecting = false;
        self.copy_selection(cx);
        self.selection = None;
        cx.notify();
    }

    /// SSH terminals paste on right-click. When the shell reports mouse
    /// events, the click belongs to the program instead.
    fn on_right_mouse_down(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        self.session.focus(true);
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if modes.mouse_reporting {
            if let Some((row, col)) = self.cell_at(event.position, window) {
                if let Some(bytes) = encode_mouse(
                    cob_term::MouseButton::Right,
                    MouseKind::Press,
                    col as u16,
                    row as u16,
                    modes,
                ) {
                    self.session.write(bytes);
                }
            }
            cx.stop_propagation();
            return;
        }
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            cx.stop_propagation();
            return;
        };
        if text.is_empty() {
            cx.stop_propagation();
            return;
        }
        self.selection = None;
        if self.search_open {
            self.search_query.push_str(&text);
            self.update_search();
        } else {
            self.write_paste(&text);
        }
        cx.notify();
        cx.stop_propagation();
    }

    fn on_right_mouse_up(
        &mut self,
        event: &gpui::MouseUpEvent,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if modes.mouse_reporting {
            if let Some((row, col)) = self.cell_at(event.position, window) {
                if let Some(bytes) = encode_mouse(
                    cob_term::MouseButton::Right,
                    MouseKind::Release,
                    col as u16,
                    row as u16,
                    modes,
                ) {
                    self.session.write(bytes);
                }
            }
        }
    }

    fn on_wheel(
        &mut self,
        event: &gpui::ScrollWheelEvent,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        if modes.mouse_reporting {
            if let Some((row, col)) = self.cell_at(event.position, window) {
                let button = match event.delta {
                    ScrollDelta::Lines(delta) if delta.y > 0.0 => {
                        Some(cob_term::MouseButton::WheelUp)
                    }
                    ScrollDelta::Pixels(delta) if f32::from(delta.y) > 0.0 => {
                        Some(cob_term::MouseButton::WheelUp)
                    }
                    _ => Some(cob_term::MouseButton::WheelDown),
                };
                if let Some(button) = button {
                    if let Some(bytes) =
                        encode_mouse(button, MouseKind::Press, col as u16, row as u16, modes)
                    {
                        self.session.write(bytes);
                    }
                }
            }
            return;
        }
        let lines = match event.delta {
            ScrollDelta::Lines(delta) => -delta.y,
            ScrollDelta::Pixels(delta) => -(f32::from(delta.y) / 18.0),
        };
        let lines = lines.round() as i32;
        if lines != 0 {
            self.session.scroll(lines * 3);
        }
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.ime_composing = false;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !text.is_empty() {
            if self.search_open {
                self.search_query.push_str(text);
                self.update_search();
            } else {
                self.session.write(text.as_bytes());
            }
        }
        self.ime_composing = false;
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_composing = !new_text.is_empty();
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
        None
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette();
        let family = terminal_font_family();
        let font: Font = gpui::font(family);
        let font_size = px(self.font_size);
        let (cell_width, line_height) = metrics(window, &font, font_size);

        let frame = self
            .frame
            .clone()
            .unwrap_or_else(|| Arc::new(Frame::empty(100, 30)));

        let element = TerminalElement {
            frame: frame.clone(),
            font,
            font_size,
            cell_width,
            line_height,
            palette: palette.clone(),
            session: self.session.clone(),
            last_size: self.last_size.clone(),
            bounds: self.bounds.clone(),
            selection: self.selection,
        };

        let exited = self.exit.is_some();
        let focus = self.focus_handle.clone();
        let entity = cx.entity();
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(to_color(palette.background))
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up_out))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_mouse_down))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_right_mouse_up))
            .on_scroll_wheel(cx.listener(Self::on_wheel))
            .child(element)
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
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
            .when(self.search_open, |this| {
                let query = if self.search_query.is_empty() {
                    "search…".to_string()
                } else {
                    self.search_query.clone()
                };
                let count = if self.search_matches.is_empty() {
                    "0/0".to_string()
                } else {
                    format!("{}/{}", self.search_index + 1, self.search_matches.len())
                };
                this.child(
                    div()
                        .absolute()
                        .top_2()
                        .right_2()
                        .w(px(250.0))
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(theme::panel_overlay())
                        .border_1()
                        .border_color(gpui::rgb(theme::border_strong()))
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .flex_1()
                                .overflow_hidden()
                                .text_color(gpui::rgb(theme::text()))
                                .child(query),
                        )
                        .child(div().text_color(gpui::rgb(theme::muted())).child(count))
                        .child(
                            div()
                                .text_color(gpui::rgb(theme::dim()))
                                .child("Enter next · Esc"),
                        ),
                )
            })
            .when(self.error.is_some(), |this| {
                this.child(
                    div()
                        .absolute()
                        .left_2()
                        .right_2()
                        .bottom_2()
                        .p_2()
                        .rounded_md()
                        .bg(gpui::rgb(theme::danger_bg()))
                        .text_color(gpui::rgb(theme::danger_text()))
                        .text_sm()
                        .child(self.error.clone().unwrap_or_default()),
                )
            })
            .when(exited, |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .p_2()
                        .flex()
                        .justify_center()
                        .bg(theme::bg_overlay())
                        .text_color(gpui::rgb(theme::muted()))
                        .text_sm()
                        .child(match self.exit {
                            Some(Some(code)) => format!("process exited with code {code}"),
                            _ => "process exited".to_string(),
                        }),
                )
            })
    }
}

fn terminal_font_family() -> &'static str {
    crate::fonts::TERMINAL_FONT_FAMILY
}

fn translate_mouse_button(button: gpui::MouseButton) -> Option<cob_term::MouseButton> {
    match button {
        MouseButton::Left => Some(cob_term::MouseButton::Left),
        MouseButton::Middle => Some(cob_term::MouseButton::Middle),
        MouseButton::Right => Some(cob_term::MouseButton::Right),
        _ => None,
    }
}

fn link_at(frame: &Frame, row: usize, col: usize) -> Option<String> {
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
fn selection_spans_text(selection: Selection) -> bool {
    let selection = selection.normalized();
    selection.start != selection.end
}

/// The text a copy-on-select drag should place on the clipboard, or `None`
/// when the drag did not select anything worth copying (no selection, a single
/// cell, or only cell padding).
fn copyable_selection_text(frame: &Frame, selection: Option<Selection>) -> Option<String> {
    let selection = selection?;
    if !selection_spans_text(selection) {
        return None;
    }
    let text = selected_text(frame, selection)?;
    (!text.is_empty()).then_some(text)
}

/// Case-folded text of one row plus the grid column of every produced
/// character. Spacer cells (the right half of a wide character) are skipped,
/// and zero-width characters stay attached to their cell's column.
fn row_search_text(frame: &Frame, row: usize) -> (String, Vec<usize>) {
    let mut text = String::new();
    let mut columns = Vec::new();
    if row >= frame.rows as usize {
        return (text, columns);
    }
    for col in 0..frame.cols as usize {
        let Some(cell) = frame.cell(row, col) else {
            break;
        };
        if cell.spacer {
            continue;
        }
        let mut push = |ch: char| {
            for lower in ch.to_lowercase() {
                text.push(lower);
                columns.push(col);
            }
        };
        push(cell.ch);
        for ch in cell.zero.iter().take(cell.zero_len as usize) {
            push(*ch);
        }
    }
    (text, columns)
}

/// Every occurrence of `needle` (already lowercased) in the frame, in grid
/// coordinates. Matching is per row: a search never spans a line break.
fn search_matches_in_frame(frame: &Frame, needle: &str) -> Vec<Selection> {
    let mut matches = Vec::new();
    if needle.is_empty() {
        return matches;
    }
    for row in 0..frame.rows as usize {
        let (lower, columns) = row_search_text(frame, row);
        let mut offset = 0;
        while offset + needle.len() <= lower.len() {
            let Some(found) = lower[offset..].find(needle) else {
                break;
            };
            let start = offset + found;
            let end = start + needle.len();
            let start_char = lower[..start].chars().count();
            let end_char = lower[..end].chars().count();
            let (Some(&start_col), Some(&end_col)) = (
                columns.get(start_char),
                columns.get(end_char.saturating_sub(1)),
            ) else {
                break;
            };
            matches.push(Selection {
                start: (row, start_col),
                end: (row, end_col),
            });
            offset = end;
        }
    }
    matches
}

fn selected_text(frame: &Frame, selection: Selection) -> Option<String> {
    let selection = selection.normalized();
    let mut rows = Vec::new();
    for row in selection.start.0..=selection.end.0 {
        if row >= frame.rows as usize {
            break;
        }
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
            if let Some(cell) = frame.cell(row, col) {
                line.push_str(&cell.text());
            }
        }
        rows.push(line.trim_end().to_string());
    }
    (!rows.is_empty()).then(|| rows.join("\n"))
}

/// One arrow-key move per typed character. `right_half` places the caret after
/// the clicked character instead of before it, which is what makes clicking
/// the right side of a glyph feel like a text editor.
///
/// Only the cursor row is editable this way: clicks on output belong to text
/// selection, and the pane refuses to edit while a full-screen or
/// mouse-reporting program owns the terminal.
fn caret_move(frame: &Frame, row: usize, col: usize, right_half: bool) -> Option<(bool, usize)> {
    if frame.modes.mouse_reporting || frame.modes.alternate_screen || frame.display_offset != 0 {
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
                .is_some_and(|cell| !cell.spacer && (cell.ch != ' ' || cell.zero_len > 0))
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

fn translate_key(keystroke: &gpui::Keystroke) -> Option<(Key, Modifiers)> {
    let mods = Modifiers {
        shift: keystroke.modifiers.shift,
        ctrl: keystroke.modifiers.control,
        alt: keystroke.modifiers.alt,
        meta: keystroke.modifiers.platform,
    };

    let base = match keystroke.key.as_str() {
        "enter" => Key::Enter,
        "tab" => Key::Tab,
        "backspace" => Key::Backspace,
        "escape" => Key::Escape,
        "up" => Key::Up,
        "down" => Key::Down,
        "left" => Key::Left,
        "right" => Key::Right,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "insert" => Key::Insert,
        "delete" => Key::Delete,
        "space" => Key::Char(' '),
        key if key.len() >= 2 && key.starts_with('f') => {
            let number: u8 = key[1..].parse().ok()?;
            Key::F(number)
        }
        key => {
            if let Some(text) = &keystroke.key_char {
                if let Some(ch) = text.chars().next() {
                    if !ch.is_control() {
                        return Some((Key::Char(ch), mods));
                    }
                }
            }
            let mut chars = key.chars();
            let ch = chars.next()?;
            if chars.next().is_some() || ch.is_control() {
                return None;
            }
            Key::Char(ch)
        }
    };

    // On layouts where the logical key differs from the typed character, the
    // typed character wins for printable input.
    if let Key::Char(_) = base {
        if let Some(text) = &keystroke.key_char {
            if let Some(ch) = text.chars().next() {
                if !ch.is_control() && text.chars().count() == 1 {
                    return Some((Key::Char(ch), mods));
                }
            }
        }
    }
    Some((base, mods))
}

fn to_color(color: cob_term::Rgb) -> gpui::Rgba {
    gpui::Rgba {
        r: color.r as f32 / 255.0,
        g: color.g as f32 / 255.0,
        b: color.b as f32 / 255.0,
        a: 1.0,
    }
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
    fn searching_non_ascii_text_does_not_panic() {
        let frame = frame_with(&["下载 中文 文件"]);
        let needle: String = "中".chars().flat_map(char::to_lowercase).collect();
        let matches = search_matches_in_frame(&frame, &needle);
        assert_eq!(
            matches,
            vec![Selection {
                start: (0, 3),
                end: (0, 3),
            }]
        );

        // Two hits in one row, and the byte offset after the first one is a
        // character boundary.
        let frame = frame_with(&["中文中文"]);
        let needle: String = "中文".chars().flat_map(char::to_lowercase).collect();
        assert_eq!(
            search_matches_in_frame(&frame, &needle),
            vec![
                Selection {
                    start: (0, 0),
                    end: (0, 1),
                },
                Selection {
                    start: (0, 2),
                    end: (0, 3),
                },
            ]
        );
    }

    #[test]
    fn search_columns_skip_wide_character_spacers() {
        let mut frame = Frame::empty(20, 1);
        frame.cells[0].ch = 'a';
        frame.cells[1].ch = '中';
        frame.cells[1].wide = true;
        frame.cells[2].spacer = true;
        frame.cells[3].ch = '文';
        frame.cells[3].wide = true;
        frame.cells[4].spacer = true;
        frame.cells[5].ch = 'a';
        let needle: String = "a".chars().flat_map(char::to_lowercase).collect();
        assert_eq!(
            search_matches_in_frame(&frame, &needle),
            vec![
                Selection {
                    start: (0, 0),
                    end: (0, 0),
                },
                Selection {
                    start: (0, 5),
                    end: (0, 5),
                },
            ]
        );
    }

    #[test]
    fn search_is_case_insensitive_and_ascii_safe() {
        let frame = frame_with(&["Hello HELLO"]);
        assert_eq!(
            search_matches_in_frame(&frame, "hello"),
            vec![
                Selection {
                    start: (0, 0),
                    end: (0, 4),
                },
                Selection {
                    start: (0, 6),
                    end: (0, 10),
                },
            ]
        );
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
    fn plain_clicks_do_not_replace_the_clipboard() {
        let frame = frame_with(&["hello"]);
        assert_eq!(copyable_selection_text(&frame, None), None);
        assert_eq!(
            copyable_selection_text(
                &frame,
                Some(Selection {
                    start: (3, 7),
                    end: (3, 7),
                })
            ),
            None
        );
        assert!(!selection_spans_text(Selection {
            start: (3, 7),
            end: (3, 7),
        }));
        assert!(selection_spans_text(Selection {
            start: (0, 1),
            end: (0, 2),
        }));
        assert!(selection_spans_text(Selection {
            start: (2, 4),
            end: (1, 0),
        }));

        // Backwards drags still copy from the normalized range.
        assert_eq!(
            copyable_selection_text(
                &frame,
                Some(Selection {
                    start: (0, 3),
                    end: (0, 1),
                })
            )
            .as_deref(),
            Some("ell")
        );
    }

    #[test]
    fn whitespace_only_drags_do_not_clear_the_clipboard() {
        let frame = frame_with(&["   "]);
        assert_eq!(
            copyable_selection_text(
                &frame,
                Some(Selection {
                    start: (0, 0),
                    end: (0, 2),
                })
            ),
            None
        );
    }

    /// A frame wide enough to place the shell caret after the end of the text.
    fn caret_frame(lines: &[&str], cols: u16) -> Frame {
        let mut frame = Frame::empty(cols, lines.len().max(1) as u16);
        for (row, line) in lines.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                frame.cells[row * cols as usize + col].ch = ch;
            }
        }
        frame.cursor.visible = true;
        frame
    }

    #[test]
    fn clicking_the_input_line_moves_the_shell_caret() {
        let mut frame = caret_frame(&["PS D:\\> echo abc"], 40);
        frame.cursor.col = 16; // after "abc"

        // The left half of a cell puts the caret before that character; the
        // right half puts it after.
        assert_eq!(caret_move(&frame, 0, 8, false), Some((false, 8)));
        assert_eq!(caret_move(&frame, 0, 8, true), Some((false, 7)));
        assert_eq!(caret_move(&frame, 0, 12, false), Some((false, 4)));
        assert_eq!(caret_move(&frame, 0, 12, true), Some((false, 3)));

        // Empty space to the right of the input means "end of the line".
        assert_eq!(caret_move(&frame, 0, 30, false), None);
        assert_eq!(caret_move(&frame, 0, 16, false), None);

        // Clicking output on another row is selection, not caret placement.
        let mut frame = caret_frame(&["PS D:\\> echo abc", "done"], 40);
        frame.cursor.col = 16;
        assert_eq!(caret_move(&frame, 1, 2, false), None);

        // Moving forward uses right arrows.
        let mut frame = caret_frame(&["PS> echo abc"], 40);
        frame.cursor.col = 8; // after "echo"
        assert_eq!(caret_move(&frame, 0, 10, false), Some((true, 2)));
    }

    #[test]
    fn clicking_a_wide_character_counts_it_once() {
        let mut frame = Frame::empty(40, 1);
        for (col, ch) in "PS> ".chars().enumerate() {
            frame.cells[col].ch = ch;
        }
        // 中 and 文 occupy two cells each; the right cell is a spacer.
        frame.cells[4].ch = '中';
        frame.cells[4].wide = true;
        frame.cells[5].spacer = true;
        frame.cells[6].ch = '文';
        frame.cells[6].wide = true;
        frame.cells[7].spacer = true;
        frame.cells[8].ch = 'a';
        frame.cells[9].ch = 'b';
        frame.cells[10].ch = 'c';
        frame.cursor.visible = true;
        frame.cursor.col = 11; // after "abc"

        // Columns: 4/5 are 中, 6/7 are 文, 8/9/10 are a/b/c.
        assert_eq!(caret_move(&frame, 0, 4, false), Some((false, 5)));
        assert_eq!(caret_move(&frame, 0, 5, false), Some((false, 4)));
        assert_eq!(caret_move(&frame, 0, 7, false), Some((false, 3)));
        assert_eq!(caret_move(&frame, 0, 9, false), Some((false, 2)));
    }

    #[test]
    fn click_to_position_yields_to_full_screen_programs() {
        let mut frame = caret_frame(&["PS> echo"], 40);
        frame.cursor.col = 8;
        assert_eq!(caret_move(&frame, 0, 3, false), Some((false, 5)));

        frame.modes.alternate_screen = true;
        assert_eq!(caret_move(&frame, 0, 3, false), None);
        frame.modes.alternate_screen = false;

        frame.modes.mouse_reporting = true;
        assert_eq!(caret_move(&frame, 0, 3, false), None);
        frame.modes.mouse_reporting = false;

        frame.display_offset = 3;
        assert_eq!(caret_move(&frame, 0, 3, false), None);
        frame.display_offset = 0;

        frame.cursor.visible = false;
        assert_eq!(caret_move(&frame, 0, 3, false), None);
    }
}
