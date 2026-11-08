//! Overlay chrome: the scrim, centring and the Esc contract.
//!
//! Dialog, context-menu and command-palette bodies stay feature-owned (their
//! content is data), but the full-window layer that makes them modal has one
//! implementation so click-outside, occlusion and the scrim cannot drift.

use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnyElement, Div, InteractiveElement, IntoElement, ParentElement, Styled, div,
};

use crate::theme::ThemeSnapshot;
use crate::ui::motion;

/// The full-window layer behind a dialog or menu. It occludes the shell and,
/// when `scrim` is set, dims it. The caller attaches the dismiss handler and
/// the dialog body.
///
/// The scrim is a child rather than the layer's own background so it can fade
/// in independently: the layer must stay a plain `Div` for callers to keep
/// chaining `.child(..)`, and an animated element cannot be extended.
///
/// `animation` comes from the caller's `enter_animation()`, so the OS
/// reduced-motion setting, the frame-budget degradation and the software-GPU
/// fallback can all switch it off; kit only paints what it is given.
pub fn backdrop(theme: &ThemeSnapshot, scrim: bool, animation: Option<Animation>) -> Div {
    let layer = div().absolute().occlude().top_0().left_0().size_full();
    if scrim {
        layer.child(motion::fade_in(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(theme.overlay()),
            "dialog-scrim",
            animation,
        ))
    } else {
        layer
    }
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

/// Wrap a dialog body so it fades in with the same motion as the scrim. The
/// wrapper is a plain `Div` around the finished card, so the card can keep its
/// own chrome and children; only opacity is animated. `animation` is the
/// caller's gated value, exactly as for [`backdrop`].
pub fn fade_body(el: impl IntoElement + 'static, animation: Option<Animation>) -> AnyElement {
    motion::fade_in(div().child(el), "dialog-body", animation)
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
