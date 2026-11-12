//! Buttons, icon buttons and toggles.
//!
//! Every clickable pill in the app (dialog footers, toolbars, the status bar,
//! the dock rail, the settings page) shares these chrome variants, so hover and
//! pressed feedback cannot drift between panels.

use gpui::prelude::FluentBuilder;
use gpui::{FontWeight, InteractiveElement, ParentElement, Styled, px, rgb};

use crate::theme::{ThemeSnapshot, blend};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonSize {
    /// Dialog footer buttons: `px_3 py_2`, card radius, small text.
    #[default]
    Dialog,
    /// Toolbar and settings buttons: `px_2 py_1`, small radius, xs text.
    Compact,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonKind {
    /// Neutral, bordered action.
    #[default]
    Secondary,
    /// The affirmative action of a dialog.
    Primary,
    /// An accent pill without a border (compact toolbar actions).
    Accent,
    /// A destructive action.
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
    match kind {
        // Border-only: a dialog must not have three equally loud filled
        // buttons. The fill belongs to Primary alone.
        ButtonKind::Secondary => el
            .border(px(border_width))
            .border_color(rgb(theme.border_soft))
            .hover(move |style| style.bg(rgb(theme.hover_strong))),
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
        ButtonKind::Danger => el
            .bg(rgb(theme.danger_bg))
            .border(px(border_width))
            .border_color(rgb(theme.danger_border))
            .text_color(rgb(theme.danger_text))
            .font_weight(FontWeight::MEDIUM)
            .hover(move |style| style.bg(rgb(theme.danger)).text_color(rgb(theme.bg))),
        ButtonKind::Ghost => el.hover(move |style| style.bg(rgb(theme.hover_strong))),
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
    let hover = theme.hover;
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
        .hover(move |style| style.bg(rgb(hover)))
}

/// A bare icon button (refresh, close, chevron): it brightens and shows a
/// hover background, with the caller keeping size and base colour.
pub fn icon_button<E>(el: E, theme: &ThemeSnapshot) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = theme.hover;
    let text = theme.text;
    el.cursor_pointer()
        .hover(move |style| style.bg(rgb(hover)).text_color(rgb(text)))
}

/// A compact mode toggle (find bar options): the on state tints the button
/// with the accent background, hover is the strong surface.
pub fn option_button<E>(el: E, theme: &ThemeSnapshot, active: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = theme.hover_strong;
    el.cursor_pointer()
        .when(active, |this| this.bg(rgb(theme.accent_bg_dim)))
        .hover(move |style| style.bg(rgb(hover)))
}

/// A toolbar / pane-header glyph: a stronger hover than a plain icon so it
/// reads as a button inside a dense bar.
pub fn toolbar_button<E>(el: E, theme: &ThemeSnapshot) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = theme.hover_strong;
    let text = theme.text;
    el.cursor_pointer()
        .hover(move |style| style.bg(rgb(hover)).text_color(rgb(text)))
}

/// A titlebar window control (minimise/maximise/close); the close button takes
/// the danger hover.
pub fn window_control_button<E>(el: E, theme: &ThemeSnapshot, danger: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let danger_bg = theme.danger_bg;
    let danger_fg = theme.danger;
    let hover = theme.hover_strong;
    el.cursor_pointer().hover(move |style| {
        if danger {
            style.bg(rgb(danger_bg)).text_color(rgb(danger_fg))
        } else {
            style.bg(rgb(hover))
        }
    })
}

/// A small square toggle used by the SEARCH option row (`.*`, `Aa`, `ab`):
/// at rest it is quiet, when on it paints the accent pill.
pub fn icon_toggle<E>(el: E, theme: &ThemeSnapshot, active: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = theme.hover;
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
                .hover(move |style| style.bg(rgb(hover)))
        })
}

/// A dock-rail / titlebar icon button: quiet until hovered, optionally active.
pub fn rail_button<E>(el: E, theme: &ThemeSnapshot, active: bool) -> E
where
    E: Styled + InteractiveElement + FluentBuilder,
{
    let hover = theme.hover;
    let selected = theme.selected;
    el.rounded(px(theme.metrics().radius_sm))
        .cursor_pointer()
        .when(active, |this| this.bg(rgb(selected)))
        .hover(move |style| style.bg(rgb(hover)))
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
