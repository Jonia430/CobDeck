//! Overlay chrome: the scrim, centring and the Esc contract.
//!
//! Dialog, context-menu and command-palette bodies stay feature-owned (their
//! content is data), but the full-window layer that makes them modal has one
//! implementation so click-outside, occlusion and the scrim cannot drift.

use gpui::prelude::FluentBuilder;
use gpui::{Div, InteractiveElement, Styled};

use crate::theme::ThemeSnapshot;

/// The full-window layer behind a dialog or menu. It occludes the shell and,
/// when `scrim` is set, dims it. The caller attaches the dismiss handler.
pub fn backdrop<E>(el: E, theme: &ThemeSnapshot, scrim: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    el.absolute()
        .occlude()
        .top_0()
        .left_0()
        .size_full()
        .when(scrim, |this| this.bg(theme.overlay()))
}

/// A backdrop whose content is vertically and horizontally centred.
pub fn centered<E: Styled + FluentBuilder>(el: E) -> E {
    el.flex().items_center().justify_center()
}

/// A backdrop whose content is horizontally centred and placed near the top,
/// the layout the command palette uses.
pub fn top_center<E: Styled + FluentBuilder>(el: E) -> E {
    el.flex().items_start().justify_center()
}

/// A transparent full-window hit layer with no scrim (context menus).
pub fn hit_layer() -> Div {
    gpui::div()
        .absolute()
        .occlude()
        .top_0()
        .left_0()
        .size_full()
}

/// The one key every overlay treats as "dismiss".
pub fn is_dismiss_key(key: &str) -> bool {
    key.eq_ignore_ascii_case("escape")
}

#[cfg(test)]
mod tests {
    use super::is_dismiss_key;

    #[test]
    fn escape_is_the_shared_dismiss_key() {
        assert!(is_dismiss_key("escape"));
        assert!(is_dismiss_key("Escape"));
        assert!(!is_dismiss_key("enter"));
        assert!(!is_dismiss_key("esc"));
    }
}
