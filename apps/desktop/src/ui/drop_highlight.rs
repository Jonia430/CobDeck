//! Shared drop-target highlight for pane layout drags.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, IntoElement, div, px};

/// Paint the translucent drop zone at a pane-area-relative rectangle.
pub(crate) fn drop_highlight(left: f32, top: f32, width: f32, height: f32, cx: &App) -> AnyElement {
    div()
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(width))
        .h(px(height))
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().primary)
        .bg(cx.theme().primary.opacity(0.16))
        .into_any_element()
}
