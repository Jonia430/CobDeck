//! Buttons, icon buttons and toggles.
//!
//! Every clickable pill in the app (dialog footers, toolbars, the dock rail,
//! the sidebar and the settings page) shares these chrome variants, so hover
//! and pressed feedback cannot drift between panels.

use gpui::prelude::FluentBuilder;
use gpui::{FontWeight, InteractiveElement, ParentElement, Styled, px, rgb};

use crate::theme::{ThemeSnapshot, blend};
use crate::ui::kit::fill;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonSize {
    /// Dialog footer buttons: `px_3 py_2`, medium radius token, small text.
    #[default]
    Dialog,
    /// Toolbar and settings buttons: `px_2 py_1`, small radius token, xs text.
    Compact,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonKind {
    /// Neutral action. A dialog footer paints it as a flat label that tints
    /// on hover (`ButtonSize::Dialog`); a toolbar keeps the outlined pill.
    #[default]
    Secondary,
    /// The affirmative action of a dialog.
    Primary,
    /// An accent pill without a border (compact toolbar actions).
    Accent,
    /// A destructive action. A dialog paints it as red text that tints on
    /// hover; a compact toolbar action keeps the filled pill.
    Danger,
    /// Transparent until hovered.
    Ghost,
}

/// Applies the shared button chrome. The feature keeps the label child, the
/// `on_click` handler and the id.
pub fn button<E>(el: E, theme: &ThemeSnapshot, kind: ButtonKind, size: ButtonSize) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let radius_sm = theme.metrics().radius_sm;
    let radius_md = theme.metrics().radius_md;
    let border_width = theme.metrics().border_width;
    let el = match size {
        ButtonSize::Dialog => el.px_3().py_2().rounded(px(radius_md)).text_sm(),
        ButtonSize::Compact => el.px_2().py_1().rounded(px(radius_sm)).text_xs(),
    };
    let el = el.cursor_pointer();
    let dialog = size == ButtonSize::Dialog;
    let hover = fill::hover(theme);
    let strong = fill::selected(theme);
    match kind {
        // A dialog footer is quiet at rest: the fill belongs to Primary
        // alone, so a neutral action is a plain label until hovered. The old
        // 1 px outline drew a grey box around every "Cancel" on the card,
        // which read as a solid chip sitting over the button.
        ButtonKind::Secondary if dialog => el
            .text_color(rgb(theme.text_secondary))
            .hover(move |style| style.bg(hover).text_color(rgb(theme.text))),
        // Toolbars and the SSH auth switch keep the outline: without it a
        // segmented control would lose the shape that says "these are
        // options" and only the filled one would be visible.
        ButtonKind::Secondary => el
            .border(px(border_width))
            .border_color(rgb(theme.border_soft))
            .hover(move |style| style.bg(strong)),
        // The affirmative action is the only filled, high-contrast button on
        // the surface: accent background, window background as its label.
        ButtonKind::Primary => el
            .bg(rgb(theme.accent))
            .border(px(border_width))
            .border_color(rgb(theme.accent))
            .text_color(rgb(theme.bg))
            .font_weight(FontWeight::MEDIUM)
            .hover(move |style| style.bg(rgb(theme.accent_hover))),
        // A quiet accent pill for toolbars; hover deepens the tint rather
        // than flipping to a filled accent (which the label could not read).
        ButtonKind::Accent => {
            let hover = blend(theme.accent_bg, theme.accent, 0.20);
            el.bg(rgb(theme.accent_bg))
                .text_color(rgb(theme.accent))
                .font_weight(FontWeight::MEDIUM)
                .hover(move |style| style.bg(rgb(hover)))
        }
        // A destructive dialog action is a red label, not a filled slab: the
        // resting danger wash (`danger_bg`) covered the whole button and
        // competed with the body copy. Hover brings the tint back, and a
        // compact toolbar action keeps its filled pill, where it sits next to
        // other chips instead of on a dialog card.
        ButtonKind::Danger if dialog => el
            .text_color(rgb(theme.danger))
            .font_weight(FontWeight::MEDIUM)
            .hover(move |style| style.bg(rgb(theme.danger_bg)).text_color(rgb(theme.danger))),
        ButtonKind::Danger => el
            .bg(rgb(theme.danger_bg))
            .border(px(border_width))
            .border_color(rgb(theme.danger_border))
            .text_color(rgb(theme.danger_text))
            .font_weight(FontWeight::MEDIUM)
            .hover(move |style| style.bg(rgb(theme.danger)).text_color(rgb(theme.bg))),
        ButtonKind::Ghost => el.hover(move |style| style.bg(strong)),
    }
}

/// A select/dropdown trigger's chrome, including the open-state border. The
/// caller adds the label and the chevron.
pub fn field_trigger<E>(el: E, theme: &ThemeSnapshot, open: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let border = if open {
        theme.accent_border
    } else {
        theme.border_strong
    };
    let hover = fill::hover(theme);
    el.h(px(32.0))
        .px_3()
        .rounded(px(theme.metrics().radius_md))
        .text_sm()
        .flex()
        .items_center()
        .gap_2()
        .bg(rgb(theme.input_bg))
        .border(px(theme.metrics().border_width))
        .border_color(rgb(border))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
}

/// A bare icon button (refresh, close, chevron): it brightens and shows a
/// hover background, with the caller keeping size and base colour.
pub fn icon_button<E>(el: E, theme: &ThemeSnapshot) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = fill::hover(theme);
    let text = theme.text;
    el.cursor_pointer()
        .hover(move |style| style.bg(hover).text_color(rgb(text)))
}

/// A compact mode toggle (find bar options): the on state tints the button
/// with the accent background, hover is the strong surface.
pub fn option_button<E>(el: E, theme: &ThemeSnapshot, active: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = fill::selected(theme);
    el.cursor_pointer()
        .when(active, |this| this.bg(rgb(theme.accent_bg_dim)))
        .hover(move |style| style.bg(hover))
}

/// A toolbar / pane-header glyph: a stronger hover than a plain icon so it
/// reads as a button inside a dense bar.
pub fn toolbar_button<E>(el: E, theme: &ThemeSnapshot) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = fill::selected(theme);
    let text = theme.text;
    el.cursor_pointer()
        .hover(move |style| style.bg(hover).text_color(rgb(text)))
}

/// A danger icon button whose hover is a style (the SSH picker's delete `×`).
pub fn window_control_button<E>(el: E, theme: &ThemeSnapshot, danger: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let danger_bg = theme.danger_bg;
    let danger_fg = theme.danger;
    let hover = fill::selected(theme);
    el.cursor_pointer().hover(move |style| {
        if danger {
            style.bg(rgb(danger_bg)).text_color(rgb(danger_fg))
        } else {
            style.bg(hover)
        }
    })
}

/// A caption button on the titlebar (`— □ ×`), lit by semantic hover state
/// rather than a hover style: the glyph is a painted path, so the caller picks
/// its colour and the button repaints when the pointer enters or leaves.
/// Close fills solid with the danger accent and the caller paints the glyph in
/// the window background, as ELYTerminal's caption close does; the other two
/// take the kit's hover wash.
pub fn caption_button<E>(el: E, theme: &ThemeSnapshot, danger: bool, hovered: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let el = el.cursor_pointer();
    if !hovered {
        return el;
    }
    if danger {
        el.bg(rgb(theme.danger))
    } else {
        el.bg(fill::hover(theme))
    }
}

/// A small square toggle used by the SEARCH option row (`.*`, `Aa`, `ab`):
/// at rest it is quiet, when on it paints the accent pill.
pub fn icon_toggle<E>(el: E, theme: &ThemeSnapshot, active: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = fill::hover(theme);
    el.w(px(20.0))
        .h(px(20.0))
        .rounded(px(theme.metrics().radius_sm))
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .flex_shrink_0()
        .cursor_pointer()
        .when(active, |this| {
            this.bg(rgb(theme.accent_bg))
                .text_color(rgb(theme.accent))
                .border(px(theme.metrics().border_width))
                .border_color(rgb(theme.accent_border))
        })
        .when(!active, |this| {
            this.text_color(rgb(theme.muted))
                .hover(move |style| style.bg(hover))
        })
}

/// A dock-rail / titlebar icon button: quiet until hovered, optionally active.
///
/// The active fill is an accent selection; a frosted window paints it as an
/// accent wash ([`fill::accent_selected`]) so the button tints the glass
/// instead of becoming a dark box on it. Hover is skipped while active: the
/// weaker hover fill would replace the selection fill on the hovered button.
pub fn rail_button<E>(el: E, theme: &ThemeSnapshot, active: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = fill::hover(theme);
    let selected = fill::accent_selected(theme);
    el.rounded(px(theme.metrics().radius_sm))
        .cursor_pointer()
        .when(active, |this| this.bg(selected))
        .when(!active, |this| this.hover(move |style| style.bg(hover)))
}

/// A settings switch. Paints a compact pill so `on`/`off` reads at a glance;
/// the feature owns the state and the click handler.
pub fn toggle<E>(el: E, theme: &ThemeSnapshot, on: bool) -> E
where
    E: Styled + InteractiveElement + ParentElement + FluentBuilder,
{
    toggle_with(el, theme, on, false)
}

/// A switch for a row that cannot be used right now: the same shape, a muted
/// track and no pointer cursor.
pub fn toggle_disabled<E>(el: E, theme: &ThemeSnapshot, on: bool) -> E
where
    E: Styled + InteractiveElement + ParentElement + FluentBuilder,
{
    toggle_with(el, theme, on, true)
}

fn toggle_with<E>(el: E, theme: &ThemeSnapshot, on: bool, disabled: bool) -> E
where
    E: Styled + InteractiveElement + ParentElement + FluentBuilder,
{
    let accent = theme.accent;
    let track = if disabled {
        theme.disabled
    } else if on {
        accent
    } else {
        theme.border_strong
    };
    let knob = if disabled { theme.faint } else { theme.bg };
    el.w(px(26.0))
        .h(px(14.0))
        .flex()
        .items_center()
        .rounded_full()
        .bg(rgb(track))
        .when(!disabled, |this| this.cursor_pointer())
        .child(
            gpui::div()
                .size(px(10.0))
                .rounded_full()
                .bg(rgb(knob))
                .ml(px(2.0))
                .when(on, |this| this.ml(px(14.0))),
        )
}
