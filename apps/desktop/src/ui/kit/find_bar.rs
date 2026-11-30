//! The find / search bar shared by the editor, the diff view and terminal
//! panes.
//!
//! A host supplies the query input element, the match count, the previous/next
//! callbacks and, for the editor, the option toggles and the replace row. The
//! chrome, geometry and absolute placement live here, so the terminal's Ctrl+F
//! box and the editor's Ctrl+F box cannot drift apart.

use std::sync::{Arc, Mutex};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, ClickEvent, InteractiveElement, MouseButton, ParentElement, Pixels,
    SharedString, Styled, Window, canvas, div, px, rgb,
};

use super::button::toolbar_button;
use super::row::{ActionTone, text_action};
use crate::theme::ThemeSnapshot;

/// A click handler owned by the bar. Boxed so the editor-only pieces (expand,
/// replace) can be `Option`s without a second generic parameter.
pub type FindAction = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// One previous/next glyph. A disabled button keeps the small square chrome so
/// the row does not reflow when the count drops to zero.
pub struct FindNav {
    pub id: &'static str,
    pub glyph: &'static str,
    pub enabled: bool,
    pub action: Option<FindAction>,
}

pub struct FindBar {
    pub id: &'static str,
    pub query: AnyElement,
    pub count: SharedString,
    pub prev: FindNav,
    pub next: FindNav,
    pub close: FindAction,
    /// `(expanded, toggle)` for the replace-row arrow; `None` hides the arrow
    /// (the terminal has nothing to replace).
    pub expand: Option<(bool, FindAction)>,
    /// Extra square option toggles (case / word / regex / preserve) between
    /// the query and the count.
    pub options: Vec<AnyElement>,
    /// The replacement input row, shown when the bar is expanded.
    pub replace: Option<AnyElement>,
    /// Repaint the mouse down from reaching the surface under the bar. The
    /// editor places its caret on any pane click, so it swallows the press;
    /// the terminal hit-tests its own Ctrl+F bounds instead and lets the
    /// press through to activate the pane.
    pub swallow_mouse: bool,
    /// Last painted bounds, for hosts that hit-test the bar themselves (the
    /// terminal keeps clicks on its box out of click-to-position).
    pub bounds: Option<Arc<Mutex<Option<Bounds<Pixels>>>>>,
}

fn nav_button(theme: &ThemeSnapshot, nav: FindNav) -> AnyElement {
    let color = if nav.enabled {
        theme.text_secondary
    } else {
        theme.disabled
    };
    let el = div()
        .id(nav.id)
        .px_1()
        .py_1()
        .rounded(px(theme.metrics().radius_sm))
        .flex_shrink_0()
        .text_xs()
        .text_color(rgb(color));
    let el = match (nav.enabled, nav.action) {
        (true, Some(action)) => toolbar_button(el, theme).on_click(action),
        _ => el,
    };
    el.child(nav.glyph).into_any_element()
}

pub fn find_bar(theme: &ThemeSnapshot, bar: FindBar) -> AnyElement {
    let FindBar {
        id,
        query,
        count,
        prev,
        next,
        close,
        expand,
        options,
        replace,
        swallow_mouse,
        bounds,
    } = bar;

    let mut row = div().flex().items_center().gap_1();
    if let Some((expanded, action)) = expand {
        row = row.child(
            text_action(
                div()
                    .id(SharedString::from(format!("{id}-expand")))
                    .w(px(18.0))
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(theme.muted)),
                theme,
                ActionTone::Inherit,
            )
            .on_click(action)
            .child(if expanded { "▾" } else { "▸" }),
        );
    }
    row = row.child(div().flex_1().min_w(px(0.0)).child(query));
    for option in options {
        row = row.child(option);
    }
    row = row
        .child(
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(theme.muted))
                .child(count),
        )
        .child(nav_button(theme, prev))
        .child(nav_button(theme, next))
        .child(
            text_action(
                div()
                    .id(SharedString::from(format!("{id}-close")))
                    .px_1()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(rgb(theme.muted)),
                theme,
                ActionTone::Inherit,
            )
            .on_click(close)
            .child("×"),
        );

    let mut root = div()
        .id(id)
        .absolute()
        .top_2()
        .right_2()
        .w(px(360.0))
        .p_2()
        .rounded(px(theme.metrics().radius_md))
        .bg(rgb(theme.panel_alt))
        .border_1()
        .border_color(rgb(theme.border_strong))
        .flex()
        .flex_col()
        .gap_1()
        .when(swallow_mouse, |this| {
            this.on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
        })
        .child(row);
    if let Some(replace) = replace {
        root = root.child(replace);
    }
    if let Some(slot) = bounds {
        root = root.child(
            canvas(
                |_, _, _| (),
                move |bounds, (), _, _| {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(bounds);
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        );
    }
    root.into_any_element()
}
