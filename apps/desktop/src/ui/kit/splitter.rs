//! Splitter seams: the 1 px line every pane boundary shares.
//!
//! elyterminal draws a column's edge as one persistent 1 px `border` line and
//! lights it to the focus colour while the resize handle is hovered. CobDeck
//! had four hand-written variants (an invisible seam, accent-on-hover only, an
//! idle `border_strong` line, and a grip pill), so the sidebar, editor, dock
//! and pane splits each read differently. The line belongs here for the same
//! reason the rows do: a visual change is one edit, and no feature can drift.
//!
//! A feature still owns its drag band — the element id, payload, cursor and
//! `on_drag`/`on_drag_move` handlers — because those differ per splitter. It
//! only asks this module how the 1 px line is painted.

use gpui::{Div, InteractiveElement, SharedString, Styled, px, rgb};

use crate::theme::ThemeSnapshot;

/// Visible thickness of a splitter line.
pub const LINE: f32 = 1.0;

/// Grab band over a splitter line. elyterminal's `Theme::handle_hit()` is
/// 6 px, and every CobDeck splitter uses it so no boundary is easier to catch
/// than another.
pub const HIT: f32 = 6.0;

/// The line at rest: `border`, so a boundary is always visible, unlike the old
/// invisible seam. It lights to `accent` while `group` is hovered, which is
/// the same "quiet until you reach for it" language as elyterminal's
/// `resize_handle` (there the focus colour plays the accent's role).
fn line(theme: &ThemeSnapshot, group: SharedString) -> Div {
    let accent = theme.accent;
    gpui::div()
        .flex_none()
        .bg(rgb(theme.border))
        .group_hover(group, move |style| style.bg(rgb(accent)))
}

/// The seam between two side-by-side panes: 1 px wide, full height.
///
/// The caller positions it (the grab band decides which edge of the band the
/// line sits on). The band must register `group` with `.group(..)`, or the
/// hover state never lights.
pub fn vline(theme: &ThemeSnapshot, group: SharedString) -> Div {
    line(theme, group).w(px(LINE)).h_full()
}

/// The seam between two stacked panes: 1 px high, full width. Same contract as
/// [`vline`].
pub fn hline(theme: &ThemeSnapshot, group: SharedString) -> Div {
    line(theme, group).w_full().h(px(LINE))
}
