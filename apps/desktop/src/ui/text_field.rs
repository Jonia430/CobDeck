//! A small single-line text field, enough for the SSH connection form.

use gpui::prelude::*;
use gpui::{
    Context, CursorStyle, FocusHandle, KeyDownEvent, MouseButton, Render, SharedString, Window,
    div, px,
};

use crate::theme;

pub struct TextField {
    value: String,
    placeholder: SharedString,
    masked: bool,
    focus: FocusHandle,
    /// Treat the initial value as selected: the first edit replaces it.
    select_all_on_type: bool,
}

impl TextField {
    pub fn new(
        value: impl Into<String>,
        placeholder: impl Into<SharedString>,
        masked: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            value: value.into(),
            placeholder: placeholder.into(),
            masked,
            focus: cx.focus_handle(),
            select_all_on_type: false,
        }
    }

    /// Pre-select the initial value so typing replaces it, like a rename box.
    pub fn select_all_on_type(mut self) -> Self {
        self.select_all_on_type = true;
        self
    }

    fn begin_edit(&mut self) {
        if self.select_all_on_type {
            self.value.clear();
            self.select_all_on_type = false;
        }
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.value.clear();
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    fn key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.control || keystroke.modifiers.platform {
            if keystroke.key == "v" {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.begin_edit();
                    self.value.push_str(&text);
                    cx.notify();
                }
                cx.stop_propagation();
            }
            return;
        }
        if keystroke.modifiers.alt {
            return;
        }

        match keystroke.key.as_str() {
            "backspace" => {
                if self.select_all_on_type {
                    self.begin_edit();
                } else {
                    self.value.pop();
                }
                cx.stop_propagation();
                cx.notify();
            }
            "enter" | "tab" | "escape" => {
                // Leave navigation to the surrounding view.
            }
            "space" => {
                self.begin_edit();
                self.value.push(' ');
                cx.stop_propagation();
                cx.notify();
            }
            _ => {
                if let Some(text) = &keystroke.key_char {
                    if let Some(ch) = text.chars().next() {
                        if !ch.is_control() && text.chars().count() == 1 {
                            self.begin_edit();
                            self.value.push(ch);
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }
                }
            }
        }
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let selected = focused && self.select_all_on_type && !self.value.is_empty();
        let display = if self.value.is_empty() {
            if focused {
                "▌".to_string()
            } else {
                self.placeholder.to_string()
            }
        } else if self.masked {
            format!("{}▌", "•".repeat(self.value.chars().count()))
        } else if selected {
            self.value.clone()
        } else if focused {
            format!("{}▌", self.value)
        } else {
            self.value.clone()
        };
        let empty = self.value.is_empty() && !focused;

        div()
            .h(px(31.0))
            .px_2()
            .flex()
            .items_center()
            .rounded_md()
            .bg(gpui::rgb(theme::input_bg()))
            .border_1()
            .border_color(gpui::rgb(if focused {
                theme::accent()
            } else {
                theme::border_strong()
            }))
            .cursor(CursorStyle::IBeam)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, window, _cx| {
                    window.focus(&this.focus);
                }),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(gpui::rgb(if empty {
                        theme::faint()
                    } else {
                        theme::text()
                    }))
                    .when(selected, |this| {
                        this.bg(gpui::rgb(theme::accent_bg()))
                            .text_color(gpui::rgb(theme::accent()))
                    })
                    .child(display),
            )
    }
}
