//! A terminal pane view: owns the session handle, consumes frames, and routes
//! keyboard, wheel and clipboard events to the session actor.

use std::sync::{Arc, Mutex};

use gpui::prelude::*;
use gpui::{
    ClipboardItem, Context, CursorStyle, FocusHandle, Font, KeyDownEvent, MouseButton, Render,
    ScrollDelta, Window, div, px,
};
use hive_agent::SessionMeta;
use hive_session::{SessionEvent, SessionHandle};
use hive_term::{Frame, Key, Modifiers, Palette, encode_key, encode_paste};

use crate::ui::terminal::{TerminalElement, metrics};

pub struct TerminalView {
    pub session: Arc<SessionHandle>,
    pub frame: Option<Arc<Frame>>,
    pub focus_handle: FocusHandle,
    pub font_size: f32,
    last_size: Arc<Mutex<(u16, u16)>>,
    pub exit: Option<Option<i32>>,
    pub error: Option<String>,
    pub meta: SessionMeta,
}

impl TerminalView {
    pub fn new(session: Arc<SessionHandle>, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let meta = session.meta();

        let frames = session.frames.clone();
        let wake = session.wake.clone();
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

        let events = session.events.clone();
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
        }
    }

    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus_handle);
    }

    pub fn palette(&self) -> Palette {
        Palette::default()
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if event.is_held {
            return;
        }
        let keystroke = &event.keystroke;
        let mods = Modifiers {
            shift: keystroke.modifiers.shift,
            ctrl: keystroke.modifiers.control,
            alt: keystroke.modifiers.alt,
            meta: keystroke.modifiers.platform,
        };

        // Clipboard shortcuts are app-level, not terminal input.
        let copy_chord = (mods.ctrl && mods.shift) || (cfg!(target_os = "macos") && mods.meta);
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
        }
        cx.stop_propagation();
    }

    fn copy_visible(&self, cx: &mut Context<Self>) {
        if let Some(frame) = &self.frame {
            cx.write_to_clipboard(ClipboardItem::new_string(frame.visible_text()));
        }
    }

    fn paste_clipboard(&self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let modes = self
                .frame
                .as_ref()
                .map(|frame| frame.modes)
                .unwrap_or_default();
            self.session.write(encode_paste(&text, modes));
        }
    }

    fn on_wheel(
        &mut self,
        event: &gpui::ScrollWheelEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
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

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette();
        let family = if cfg!(target_os = "windows") {
            "Cascadia Mono"
        } else if cfg!(target_os = "macos") {
            "Menlo"
        } else {
            "DejaVu Sans Mono"
        };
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
        };

        let exited = self.exit.is_some();
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(to_color(palette.background))
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, _cx| {
                    window.focus(&this.focus_handle);
                    this.session.focus(true);
                }),
            )
            .on_scroll_wheel(cx.listener(Self::on_wheel))
            .child(element)
            .when(self.error.is_some(), |this| {
                this.child(
                    div()
                        .absolute()
                        .left_2()
                        .right_2()
                        .bottom_2()
                        .p_2()
                        .rounded_md()
                        .bg(gpui::rgb(0x3a1518))
                        .text_color(gpui::rgb(0xffb4b4))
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
                        .bg(gpui::rgba(0x080a0de0))
                        .text_color(gpui::rgb(0x8b95a5))
                        .text_sm()
                        .child(match self.exit {
                            Some(Some(code)) => format!("process exited with code {code}"),
                            _ => "process exited".to_string(),
                        }),
                )
            })
    }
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

fn to_color(color: hive_term::Rgb) -> gpui::Rgba {
    gpui::Rgba {
        r: color.r as f32 / 255.0,
        g: color.g as f32 / 255.0,
        b: color.b as f32 / 255.0,
        a: 1.0,
    }
}
