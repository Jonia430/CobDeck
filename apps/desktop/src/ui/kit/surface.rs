//! Containers: the dialog card, the floating menu surface and the command
//! palette.
//!
//! These own the border, radius, background and elevation decisions so a
//! dialog, a dropdown and the palette cannot disagree about the card chrome.

use gpui::prelude::FluentBuilder;
use gpui::{Div, InteractiveElement, Styled, px, rgb};

use crate::theme::ThemeSnapshot;
use crate::ui::material::{Elevation, FLOATING_ALPHA, elevation};

/// A dialog/command-palette card: panel background, strong border, large
/// radius, padding and a column layout.
pub fn card(theme: &ThemeSnapshot, width: Option<f32>) -> Div {
    gpui::div()
        .when_some(width, |this, width| this.w(px(width)))
        .rounded(px(theme.metrics().radius_md))
        .bg(rgb(theme.panel))
        .border(px(theme.metrics().border_width))
        .border_color(rgb(theme.border_strong))
        .shadow(elevation(theme, Elevation::Raised))
        .p_5()
        .flex()
        .flex_col()
        .gap_3()
}

/// The command palette: a wide card near the top of the window. Same chrome as
/// a menu, with the larger elevation and radius the palette needs.
pub fn palette(theme: &ThemeSnapshot) -> Div {
    floating_surface(theme)
        .rounded(px(theme.metrics().radius_md + 2.0))
        .flex()
        .flex_col()
        .overflow_hidden()
}

/// A floating dropdown/menu surface.
pub fn menu_surface(theme: &ThemeSnapshot) -> Div {
    floating_surface(theme).p_1()
}

/// Shared chrome for anything that floats above the shell: translucent panel,
/// strong border, large radius and the floating elevation. No padding — the
/// caller decides the interior.
fn floating_surface(theme: &ThemeSnapshot) -> Div {
    gpui::div()
        .occlude()
        .rounded(px(theme.metrics().radius_md))
        .border(px(theme.metrics().border_width))
        .border_color(rgb(theme.border_strong))
        // Nearly opaque: content behind shows through just enough to read as
        // a separate layer, without lowering text contrast.
        .bg(theme.translucent(theme.panel, FLOATING_ALPHA))
        .shadow(elevation(theme, Elevation::Floating))
}
