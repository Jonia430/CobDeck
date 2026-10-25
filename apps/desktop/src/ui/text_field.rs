//! A small single-line text field, enough for dialogs and forms.

use std::ops::Range;

use gpui::prelude::*;
use gpui::{
    Bounds, Context, CursorStyle, ElementInputHandler, EntityInputHandler, FocusHandle,
    KeyDownEvent, MouseButton, Pixels, Point, Render, SharedString, UTF16Selection, Window, canvas,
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
    /// UTF-8 byte range currently owned by the IME composition.
    marked_range: Option<Range<usize>>,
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
            marked_range: None,
        }
    }

    /// Pre-select the initial value so typing replaces it, like a rename box.
    pub fn select_all_on_type(mut self) -> Self {
        self.select_all_on_type = true;
        self
    }

    fn begin_edit(&mut self) {
        self.marked_range = None;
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
        self.marked_range = None;
        self.select_all_on_type = false;
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    fn replace_range(&mut self, range: Range<usize>, text: &str) -> usize {
        let start = range.start.min(self.value.len());
        let end = range.end.min(self.value.len());
        self.value.replace_range(start..end, text);
        start + text.len()
    }

    fn key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // While an IME composition is active, the composition handler owns the
        // text. Let Windows finish the candidate before normal key editing.
        if self.marked_range.is_some() {
            return;
        }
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
            _ => {
                // Printable characters arrive through WM_CHAR and the input
                // handler, which also handles IME composition.
            }
        }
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
        let len = utf16_len(&self.value);
        if self.select_all_on_type && len > 0 {
            Some(UTF16Selection {
                range: 0..len,
                reversed: false,
            })
        } else {
            Some(UTF16Selection {
                range: len..len,
                reversed: false,
            })
        }
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range.clone().map(|range| {
            byte_to_utf16(&self.value, range.start)..byte_to_utf16(&self.value, range.end)
        })
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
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
        if range_utf16.is_none() && marked.is_none() && self.select_all_on_type {
            self.value.clear();
            self.select_all_on_type = false;
        }
        let range = range_utf16
            .map(|range| {
                utf16_to_byte(&self.value, range.start)..utf16_to_byte(&self.value, range.end)
            })
            .or(marked)
            .unwrap_or(self.value.len()..self.value.len());
        self.replace_range(range, text);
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
        let marked = self.marked_range.take();
        if range_utf16.is_none() && marked.is_none() && self.select_all_on_type {
            self.value.clear();
            self.select_all_on_type = false;
        }
        let range = range_utf16
            .map(|range| {
                utf16_to_byte(&self.value, range.start)..utf16_to_byte(&self.value, range.end)
            })
            .or(marked)
            .unwrap_or(self.value.len()..self.value.len());
        let end = self.replace_range(range.clone(), new_text);
        self.marked_range = Some(range.start..end);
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
        Some(utf16_len(&self.value))
    }
}

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let selected = focused && self.select_all_on_type && !self.value.is_empty();
        let composing = self.marked_range.is_some();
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
        } else if composing {
            self.value.clone()
        } else if focused {
            format!("{}▌", self.value)
        } else {
            self.value.clone()
        };
        let empty = self.value.is_empty() && !focused;
        let focus = self.focus.clone();
        let entity = cx.entity();

        div()
            .relative()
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
                    .when(composing, |this| this.underline())
                    .child(display),
            )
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
    }
}
