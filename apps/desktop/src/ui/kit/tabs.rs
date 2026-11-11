//! Tab chrome shared by the editor tab bar and the settings page.
//!
//! The two tabs differ only in size and wording, so they share one hover /
//! selected / close implementation.

use gpui::prelude::FluentBuilder;
use gpui::{FontWeight, Hsla, InteractiveElement, Styled, px, rgb, transparent_black};

use crate::theme::ThemeSnapshot;

/// A pane/editor tab in the window tab bar.
///
/// The active tab is the raised plane plus a 2 px accent underline. The
/// underline is painted as a bottom border that is always 2 px wide and only
/// changes colour, so switching tabs cannot shift the label by a pixel. The
/// separator border on the right is gone: with a filled active tab and a
/// transparent idle one, a vertical line on every tab was noise.
pub fn editor_tab<E>(el: E, theme: &ThemeSnapshot, active: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = theme.hover;
    let active_bg = theme.panel_alt;
    let indicator: Hsla = if active {
        rgb(theme.accent).into()
    } else {
        transparent_black()
    };
    el.h_full()
        .px_3()
        .flex()
        .items_center()
        .gap_2()
        .border_b_2()
        .border_color(indicator)
        .cursor_pointer()
        .when(active, |this| {
            this.bg(rgb(active_bg)).font_weight(FontWeight::MEDIUM)
        })
        .hover(move |style| style.bg(rgb(hover)))
}

/// The label inside an editor tab, dimmed while inactive.
pub fn editor_tab_label<E: Styled>(el: E, theme: &ThemeSnapshot, active: bool) -> E {
    el.text_sm()
        .text_color(rgb(if active { theme.text } else { theme.muted }))
}

/// The zoom marker painted next to a zoomed tab's name.
pub fn zoom_marker<E: Styled>(el: E, theme: &ThemeSnapshot) -> E {
    el.text_sm()
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(theme.accent))
}

/// A settings-page section tab: a full-size chip that becomes the raised
/// plane with accent text when active. The tab bar carries no rule of its
/// own, so the selected chip is the only thing that reads as "current page".
pub fn section_tab<E>(el: E, theme: &ThemeSnapshot, active: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = theme.hover;
    let hover_text = theme.text;
    el.px_3()
        .py_2()
        .rounded(px(theme.metrics().radius_sm))
        .text_sm()
        .text_color(rgb(if active { theme.accent } else { theme.muted }))
        .when(active, |this| {
            this.bg(rgb(theme.selected)).font_weight(FontWeight::MEDIUM)
        })
        .cursor_pointer()
        .hover(move |style| style.bg(rgb(hover)).text_color(rgb(hover_text)))
}

/// The `×` that closes a tab.
pub fn tab_close<E>(el: E, theme: &ThemeSnapshot) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let text = theme.text;
    let strong = theme.hover_strong;
    el.px_1()
        .rounded(px(theme.metrics().radius_sm))
        .text_xs()
        .text_color(rgb(theme.muted))
        .cursor_pointer()
        .hover(move |style| style.text_color(rgb(text)).bg(rgb(strong)))
}
