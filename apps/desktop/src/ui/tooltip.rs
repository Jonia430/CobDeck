//! Small text tooltips shared by dock rows, buttons and form fields.

use gpui::prelude::*;
use gpui::{Context, Render, Window, div, px};

use std::sync::Arc;

use crate::theme;

/// Minimal multi-line text tooltip for decorations and controls.
pub struct TextTooltip {
    pub lines: Vec<String>,
    theme: Arc<theme::ThemeSnapshot>,
}

impl TextTooltip {
    pub fn new(theme: Arc<theme::ThemeSnapshot>, lines: Vec<String>) -> Self {
        Self { lines, theme }
    }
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
            .bg(gpui::rgb(self.theme.panel_alt))
            .border_1()
            .border_color(gpui::rgb(self.theme.border_strong))
            .text_xs()
            .text_color(gpui::rgb(self.theme.text_secondary))
            // A long line (for example a full agent session topic) wraps at
            // the tooltip's max width instead of running off the screen.
            .children(
                self.lines
                    .iter()
                    .cloned()
                    .map(|line| div().whitespace_normal().child(line)),
            )
    }
}
