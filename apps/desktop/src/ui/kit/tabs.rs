//! Tab chrome shared by the editor and pane tab bars.

use gpui::prelude::FluentBuilder;
use gpui::{FontWeight, Hsla, InteractiveElement, Styled, px, rgb, transparent_black};

use crate::theme::ThemeSnapshot;
use crate::ui::kit::fill;

/// A pane/editor tab in the window tab bar.
///
/// The active tab is the raised plane plus a 2 px accent underline. The
/// underline is painted as a bottom border that is always 2 px wide and only
/// changes colour, so switching tabs cannot shift the label by a pixel. The
/// separator border on the right is gone: with a filled active tab and a
/// transparent idle one, a vertical line on every tab was noise.
///
/// On a frosted window the plane is a wash ([`fill::active_plane`]) rather
/// than the opaque `panel_alt`, so the active tab tints the glass instead of
/// punching a dark rectangle through it. Only an idle tab takes the hover
/// fill: hovering the active one must not replace its (stronger) plane with
/// the weaker hover wash and make the selected tab look deselected.
pub fn editor_tab<E>(el: E, theme: &ThemeSnapshot, active: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = fill::hover(theme);
    let active_bg = fill::active_plane(theme);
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
            this.bg(active_bg).font_weight(FontWeight::MEDIUM)
        })
        .when(!active, |this| this.hover(move |style| style.bg(hover)))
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

/// The `×` that closes a tab.
pub fn tab_close<E>(el: E, theme: &ThemeSnapshot) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let text = theme.text;
    let strong = fill::selected(theme);
    el.px_1()
        .rounded(px(theme.metrics().radius_sm))
        .text_xs()
        .text_color(rgb(theme.muted))
        .cursor_pointer()
        .hover(move |style| style.text_color(rgb(text)).bg(strong))
}
