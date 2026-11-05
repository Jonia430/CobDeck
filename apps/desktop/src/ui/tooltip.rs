//! Small text tooltips shared by dock rows, buttons and form fields.

use gpui::prelude::*;
use gpui::{Context, Render, Window, div, px};

use crate::theme;

/// Minimal multi-line text tooltip for decorations and controls.
pub struct TextTooltip {
    pub lines: Vec<String>,
}

impl Render for TextTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .px_2()
            .py_1()
            .max_w(px(420.0))
            .bg(gpui::rgb(theme::panel_alt()))
            .border_1()
            .border_color(gpui::rgb(theme::border_strong()))
            .text_xs()
            .text_color(gpui::rgb(theme::text_secondary()))
            .children(self.lines.iter().cloned().map(|line| div().child(line)))
    }
}
