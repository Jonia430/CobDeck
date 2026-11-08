//! Containers: the dialog card and the floating menu surface.
//!
//! These own the border, radius and background decisions so a dialog and a
//! dropdown cannot disagree about the card chrome.

use gpui::prelude::FluentBuilder;
use gpui::{Div, InteractiveElement, Styled, px, rgb};

use crate::theme::ThemeSnapshot;

/// A dialog/command-palette card: panel background, strong border, large
/// radius, padding and a column layout.
pub fn card(theme: &ThemeSnapshot, width: Option<f32>) -> Div {
    gpui::div()
        .when_some(width, |this, width| this.w(px(width)))
        .rounded(px(theme.metrics().radius_md))
        .bg(rgb(theme.panel))
        .border(px(theme.metrics().border_width))
        .border_color(rgb(theme.border_strong))
        .p_5()
        .flex()
        .flex_col()
        .gap_3()
}

/// A floating dropdown/menu surface.
pub fn menu_surface(theme: &ThemeSnapshot) -> Div {
    gpui::div()
        .occlude()
        .rounded(px(theme.metrics().radius_md))
        .border(px(theme.metrics().border_width))
        .border_color(rgb(theme.border_strong))
        .bg(rgb(theme.panel))
        .p_1()
}
