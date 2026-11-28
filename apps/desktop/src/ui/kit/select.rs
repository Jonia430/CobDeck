//! Shared floating select chrome.
//!
//! A select's trigger stays in normal layout; its options are deferred into an
//! absolutely positioned overlay. Keeping that split here prevents a feature
//! from accidentally expanding its dialog when the options open.

use gpui::prelude::FluentBuilder;
use gpui::{
    Animation, AnyElement, AppContext as _, Div, ElementId, InteractiveElement, IntoElement,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, deferred, px, rgb,
};

use crate::theme::ThemeSnapshot;
use crate::ui::kit::row::{RowProps, row};
use crate::ui::kit::{field_trigger, menu_surface};
use crate::ui::motion::fade_in;
use crate::ui::tooltip::TextTooltip;

/// The visible control. The caller attaches the feature-specific click
/// listener; layout, label placement and the open chevron stay shared.
pub fn select_trigger(
    id: impl Into<ElementId>,
    theme: &ThemeSnapshot,
    open: bool,
    label: impl Into<SharedString>,
    leading: Option<AnyElement>,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    field_trigger(gpui::div().id(id).w_full(), theme, open)
        .child(
            gpui::div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .when_some(leading, |this, leading| {
                    this.child(
                        gpui::div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .flex()
                            .items_center()
                            .child(leading),
                    )
                })
                .child(
                    gpui::div()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .truncate()
                        .text_sm()
                        .text_color(rgb(theme.text))
                        .child(label),
                ),
        )
        .child(
            gpui::div()
                .flex_shrink_0()
                .text_xs()
                .text_color(rgb(theme.muted))
                .child(if open { "▴" } else { "▾" }),
        )
}

/// One option row inside a select menu.
///
/// Every dropdown (settings selects, the theme list, the SSH OneKey picker)
/// renders its options through [`select_option`], so row height, the
/// hover/selected fill, single-line truncation and the accent colour of the
/// current value live in one place. A feature supplies only the label,
/// optional leading/trailing accessories and a tooltip for a long label; the
/// returned stateful row is where `on_click` attaches.
#[derive(Default)]
pub struct SelectOption {
    label: SharedString,
    selected: bool,
    height: f32,
    padding_left: f32,
    padding_right: f32,
    leading: Option<AnyElement>,
    trailing: Option<AnyElement>,
    tooltip: Option<SharedString>,
}

impl SelectOption {
    pub fn new(label: impl Into<SharedString>, selected: bool) -> Self {
        Self {
            label: label.into(),
            selected,
            height: 30.0,
            padding_left: 8.0,
            padding_right: 8.0,
            ..Self::default()
        }
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    /// A decoration before the label (the theme swatch).
    pub fn leading(mut self, element: AnyElement) -> Self {
        self.leading = Some(element);
        self
    }

    /// A decoration after the label (a theme's dark/light scheme, a saved
    /// user name).
    pub fn trailing(mut self, element: AnyElement) -> Self {
        self.trailing = Some(element);
        self
    }

    /// Show the full text on hover. Used when the label truncates.
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }
}

/// The shared option row. The caller attaches its own click handler.
pub fn select_option(
    id: impl Into<ElementId>,
    theme: &ThemeSnapshot,
    option: SelectOption,
) -> Stateful<Div> {
    let SelectOption {
        label,
        selected,
        height,
        padding_left,
        padding_right,
        leading,
        trailing,
        tooltip,
    } = option;
    let row = row(
        gpui::div().id(id),
        theme,
        RowProps {
            height,
            padding_left,
            padding_right,
            ..RowProps::list().selected(selected)
        },
    )
    .gap_2()
    .children(leading)
    .child(
        gpui::div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_xs()
            .text_color(rgb(if selected { theme.accent } else { theme.text }))
            .child(label),
    )
    .children(trailing);
    match tooltip {
        Some(text) => {
            // The tooltip view needs an owned snapshot. It is built only when
            // the tooltip actually shows, not during layout.
            let theme = std::sync::Arc::new(theme.clone());
            row.tooltip(move |_window, cx| {
                cx.new(|_| TextTooltip::new(theme.clone(), vec![text.to_string()]))
                    .into()
            })
        }
        None => row,
    }
}

/// The floating options layer. `width = None` follows the trigger's width;
/// `Some` is used beside another control and grows left from the trigger.
pub fn select_menu(
    id: &str,
    theme: &ThemeSnapshot,
    width: Option<f32>,
    header: Option<AnyElement>,
    options: Vec<AnyElement>,
    animation: Option<Animation>,
) -> AnyElement {
    let menu_id = SharedString::from(format!("{id}-menu"));
    let options_id = SharedString::from(format!("{id}-options"));
    let mut menu = menu_surface(theme)
        .id(menu_id)
        .absolute()
        .top(px(36.0))
        .right_0()
        .max_h(px(280.0))
        .flex()
        .flex_col()
        .gap_1();
    menu = match width {
        Some(width) => menu.w(px(width.max(200.0))),
        None => menu.w_full(),
    };
    let options = gpui::div()
        .id(options_id)
        .min_h(px(0.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap_1()
        .children(options);
    if let Some(header) = header {
        menu = menu.child(header);
    }
    let menu = menu.child(options);
    // A deferred child is prepainted after its owning dialog's scope has
    // returned, so the scope has to be attached inside `deferred`.
    deferred(crate::ui::rem_scope::dialog(fade_in(
        menu,
        "select-menu-enter",
        animation,
    )))
    .into_any_element()
}
