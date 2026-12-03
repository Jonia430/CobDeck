//! One real local shell, rendered through the shared `cob-terminal-ui`
//! element. The pane owns the session handle, consumes immutable frames, and
//! routes keyboard, IME, wheel and clipboard input to the session actor.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cob_agent::SessionStatus;
use cob_session::{SessionConfig, SessionEvent, SessionHandle, spawn_local};
use cob_term::{Frame, Key, Modifiers, encode_key};
use cob_terminal_ui::{
    TerminalElement, TerminalPaintCache, grid_size, metrics, pane_is_measurable,
};
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, EntityInputHandler,
    EventEmitter, FocusHandle, Font, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point,
    Render, ScrollDelta, ScrollEvent, SharedString, UTF16Selection, Window, canvas, div, px,
};

/// Signal to the shell: the pane's title/status changed, or the process exited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneEvent {
    Changed,
    Activated,
}

impl EventEmitter<PaneEvent> for TerminalPane {}

pub struct TerminalPane {
    session: Rc<SessionHandle>,
    frame: Option<Arc<Frame>>,
    focus: FocusHandle,
    base_title: SharedString,
    font_size: Pixels,
    palette: cob_term::Palette,
    paint_cache: Rc<RefCell<TerminalPaintCache>>,
    last_grid: Rc<Cell<Option<(u16, u16)>>>,
    ime_preedit: String,
    ime_selection: Option<Range<usize>>,
    exit: Option<Option<i32>>,
    bell_until: Option<Instant>,
    cwd: PathBuf,
    _task: gpui_kit::Task<()>,
}

impl TerminalPane {
    pub fn new(
        cx: &mut Context<Self>,
        cwd: PathBuf,
        font_size: Pixels,
        palette: cob_term::Palette,
    ) -> Self {
        let (session, task) = Self::start_session(&cwd, palette, cx);
        let base_title = SharedString::from(session.label().to_string());
        Self {
            session,
            frame: None,
            focus: cx.focus_handle(),
            base_title,
            font_size,
            palette,
            paint_cache: Rc::new(RefCell::new(TerminalPaintCache::default())),
            last_grid: Rc::new(Cell::new(None)),
            ime_preedit: String::new(),
            ime_selection: None,
            exit: None,
            bell_until: None,
            cwd,
            _task: task,
        }
    }

    fn start_session(
        cwd: &Path,
        palette: cob_term::Palette,
        cx: &mut Context<Self>,
    ) -> (Rc<SessionHandle>, gpui_kit::Task<()>) {
        let config = SessionConfig {
            cwd: Some(cwd.to_path_buf()),
            cols: 120,
            rows: 32,
            palette,
            label: String::new(),
            ..Default::default()
        };
        let session = Rc::new(
            spawn_local(config).expect("failed to start a local shell for the 1.0 workspace"),
        );
        let wake = session.wake().clone();
        let task = cx.spawn(async move |this, cx| {
            while wake.recv().await.is_ok() {
                if this.update(cx, |this, cx| this.on_wake(cx)).is_err() {
                    return;
                }
            }
        });
        (session, task)
    }

    pub fn title(&self) -> SharedString {
        self.base_title.clone()
    }

    pub fn status(&self) -> (SessionStatus, Option<String>) {
        let meta = self.session.meta();
        (
            meta.status,
            meta.agent.as_ref().map(|agent| agent.name.clone()),
        )
    }

    pub fn cwd(&self) -> &std::path::Path {
        &self.cwd
    }

    /// Keep the program's PTY size stable while a splitter moves. The local
    /// grid continues to reflow against the live pane bounds.
    pub fn hold_pty(&self, held: bool) {
        self.session.hold_pty(held);
    }

    pub fn grab_focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn set_style(
        &mut self,
        font_size: Pixels,
        palette: cob_term::Palette,
        cx: &mut Context<Self>,
    ) {
        let palette_changed = self.palette != palette;
        self.font_size = font_size;
        self.palette = palette;
        if palette_changed {
            self.session.set_palette(self.palette);
        }
        cx.notify();
    }

    fn on_wake(&mut self, cx: &mut Context<Self>) {
        if let Some(frame) = self.session.frames().take() {
            self.frame = Some(frame);
        }
        let mut changed = false;
        while let Ok(event) = self.session.events().try_recv() {
            match event {
                SessionEvent::Clipboard(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                SessionEvent::Bell => {
                    self.bell_until = Some(Instant::now() + Duration::from_millis(140));
                }
                SessionEvent::Meta => {
                    changed = true;
                }
                SessionEvent::Exited { code } => {
                    self.exit = Some(code);
                    changed = true;
                }
                SessionEvent::Error(message) => {
                    log::warn!("terminal session error: {message}");
                }
                _ => {}
            }
        }
        cx.notify();
        if changed {
            cx.emit(PaneEvent::Changed);
        }
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        let (session, task) = Self::start_session(&self.cwd, self.palette, cx);
        self.session = session;
        self.base_title = SharedString::from(self.session.label().to_string());
        self._task = task;
        self.frame = None;
        self.exit = None;
        self.last_grid.set(None);
        *self.paint_cache.borrow_mut() = TerminalPaintCache::default();
        cx.notify();
        cx.emit(PaneEvent::Changed);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // A key the IME owns never arrives here; typed text reaches the pane
        // through `ElementInputHandler` below.
        if event.prefer_character_input {
            return;
        }
        let keystroke = &event.keystroke;
        let mods = Modifiers {
            shift: keystroke.modifiers.shift,
            ctrl: keystroke.modifiers.control,
            alt: keystroke.modifiers.alt,
            meta: keystroke.modifiers.platform,
        };

        // Ctrl+Shift+V: paste. Plain Ctrl+V stays with the shell because
        // readline uses it for quoted insert.
        if mods.ctrl && mods.shift && keystroke.key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.session.paste(text);
            }
            cx.stop_propagation();
            return;
        }
        // Ctrl+Shift+C: copy the selection. v1 has no terminal selection yet;
        // the chord is consumed so it cannot reach the shell as Ctrl+C.
        if mods.ctrl && mods.shift && keystroke.key == "c" {
            cx.stop_propagation();
            return;
        }

        // Printable text arrives through WM_CHAR / the IME handler.
        if is_plain_text_key(keystroke, &mods) {
            return;
        }

        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();

        // While scrolled into scrollback the navigation keys move the view.
        let scrolled = self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.display_offset > 0);
        if scrolled {
            let rows = self
                .frame
                .as_ref()
                .map(|frame| i32::from(frame.rows))
                .unwrap_or(1);
            let plain = !(mods.shift || mods.ctrl || mods.alt || mods.meta);
            if plain {
                match keystroke.key.as_str() {
                    "up" => {
                        self.session.scroll(1);
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "down" => {
                        self.session.scroll_to_bottom();
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "pageup" => {
                        self.session.scroll(rows.saturating_sub(1).max(1));
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    "pagedown" => {
                        self.session.scroll(-rows.saturating_sub(1).max(1));
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                    _ => {}
                }
            }
            self.session.scroll_to_bottom();
        }

        let Some((key, mods)) = translate_key(keystroke) else {
            return;
        };
        if let Some(bytes) = encode_key(key, mods, modes) {
            self.session.write(bytes);
        }
        cx.stop_propagation();
    }

    fn on_mouse_down(
        &mut self,
        _event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        cx.emit(PaneEvent::Activated);
    }

    fn on_wheel(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let modes = self
            .frame
            .as_ref()
            .map(|frame| frame.modes)
            .unwrap_or_default();
        let lines = match event.delta {
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / 18.0,
        }
        .round() as i32;
        if lines == 0 {
            return;
        }
        if modes.alternate_screen {
            // Full-screen programs have no scrollback of their own; turn the
            // wheel into cursor keys, like xterm's alternateScroll.
            let key = if lines > 0 { Key::Up } else { Key::Down };
            for _ in 0..lines.unsigned_abs().min(10) {
                if let Some(bytes) = encode_key(key, Modifiers::NONE, modes) {
                    self.session.write(bytes);
                }
            }
        } else {
            self.session.scroll(lines * 3);
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for TerminalPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let font = Font {
            family: cx.theme().mono_font_family.clone(),
            ..Default::default()
        };
        let font_size = self.font_size;
        let (cell_width, line_height) = metrics(window, &font, font_size);
        let padding = px(4.0);
        let palette = self.palette;
        let frame = self
            .frame
            .clone()
            .unwrap_or_else(|| Arc::new(Frame::empty(120, 32)));

        let element = TerminalElement {
            frame,
            font,
            font_size,
            cell_width,
            line_height,
            padding,
            palette,
            selection: None,
            selection_bg: 0,
            frosted: false,
            behind: None,
            cache: self.paint_cache.clone(),
            ime_preedit: None,
            suggestion: None,
        };

        let entity = cx.entity();
        let focus = self.focus.clone();
        let session = self.session.clone();
        let last_grid = self.last_grid.clone();
        let accent = cx.theme().primary;
        let bell = self.bell_until.is_some_and(|until| until > Instant::now());
        let preedit = self.ime_preedit.clone();
        let exited = self.exit;

        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_scroll(cx.listener(Self::on_wheel))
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
                        if !pane_is_measurable(bounds, cell_width, line_height, padding) {
                            return;
                        }
                        let (cols, rows) = grid_size(bounds, cell_width, line_height, padding);
                        let previous = last_grid.get();
                        if previous != Some((cols, rows)) {
                            last_grid.set(Some((cols, rows)));
                            let session = session.clone();
                            window.defer(cx, move |_window, _cx| {
                                if previous.is_none() {
                                    session.resize_initial(cols, rows);
                                } else {
                                    session.resize(cols, rows);
                                }
                            });
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .children(bell.then(|| div().absolute().inset_0().border_1().border_color(accent)))
            .children((!preedit.is_empty()).then(|| {
                div()
                    .absolute()
                    .left(px(8.0))
                    .bottom(px(8.0))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(gpui_kit::rgba(0x000000cc))
                    .text_color(gpui_kit::rgb(0xffffff))
                    .text_sm()
                    .child(preedit.clone())
            }))
            .children(exited.map(|code| {
                div()
                    .absolute()
                    .left(px(0.0))
                    .right(px(0.0))
                    .bottom(px(0.0))
                    .px_3()
                    .py_2()
                    .bg(gpui_kit::rgba(0x000000cc))
                    .child(
                        gpui_kit::component::h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                gpui_kit::component::label::Label::new(match code {
                                    Some(code) => format!("进程已退出（{code}）"),
                                    None => "进程已退出".to_string(),
                                })
                                .text_xs(),
                            )
                            .child(div().flex_1())
                            .child(
                                gpui_kit::component::button::Button::new("restart-pane")
                                    .xsmall()
                                    .label("重新启动")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.restart(cx);
                                    })),
                            ),
                    )
            }))
    }
}

impl EntityInputHandler for TerminalPane {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.ime_preedit.is_empty() {
            return None;
        }
        let start = utf16_to_byte(&self.ime_preedit, range_utf16.start)?;
        let end = utf16_to_byte(&self.ime_preedit, range_utf16.end)?.max(start);
        *adjusted_range = Some(range_utf16);
        Some(self.ime_preedit[start..end].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let range = self
            .ime_selection
            .clone()
            .filter(|_| !self.ime_preedit.is_empty())
            .unwrap_or(0..0);
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        (!self.ime_preedit.is_empty()).then(|| 0..self.ime_preedit.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let drawn = !self.ime_preedit.is_empty();
        self.ime_preedit.clear();
        self.ime_selection = None;
        if drawn {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preedit_drawn = !self.ime_preedit.is_empty();
        if !text.is_empty() {
            if self
                .frame
                .as_ref()
                .is_some_and(|frame| frame.display_offset > 0)
            {
                self.session.scroll_to_bottom();
            }
            // The actor encodes the text for the terminal mode in force,
            // including the Win32 input record path (DECSET 9001).
            self.session.write_text(text.to_string());
        }
        self.ime_preedit.clear();
        self.ime_selection = None;
        if preedit_drawn {
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ime_preedit = new_text.to_string();
        self.ime_selection = new_selected_range;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // The whole pane is the input element; the platform places the IME
        // candidate window against it.
        None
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

fn utf16_to_byte(text: &str, offset: usize) -> Option<usize> {
    if offset == 0 {
        return Some(0);
    }
    let mut utf16 = 0;
    for (byte, ch) in text.char_indices() {
        if utf16 == offset {
            return Some(byte);
        }
        utf16 += ch.len_utf16();
        if utf16 > offset {
            return None;
        }
    }
    (utf16 == offset).then_some(text.len())
}

fn is_plain_text_key(keystroke: &gpui_kit::Keystroke, mods: &Modifiers) -> bool {
    if mods.ctrl || mods.alt || mods.meta {
        return false;
    }
    keystroke.key_char.as_deref().is_some_and(|text| {
        let mut chars = text.chars();
        matches!((chars.next(), chars.next()), (Some(ch), None) if !ch.is_control())
    })
}

fn translate_key(keystroke: &gpui_kit::Keystroke) -> Option<(Key, Modifiers)> {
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
            if let Some(text) = &keystroke.key_char
                && let Some(ch) = text.chars().next()
                && !ch.is_control()
            {
                return Some((Key::Char(ch), mods));
            }
            let mut chars = key.chars();
            let ch = chars.next()?;
            if chars.next().is_some() || ch.is_control() {
                return None;
            }
            Key::Char(ch)
        }
    };

    if let Key::Char(_) = base
        && let Some(text) = &keystroke.key_char
        && let Some(ch) = text.chars().next()
        && !ch.is_control()
        && text.chars().count() == 1
    {
        return Some((Key::Char(ch), mods));
    }
    Some((base, mods))
}
