//! State fills: hover, list selection, the rail's active button and the
//! active tab plane.
//!
//! A solid window paints the palette's opaque state colour. A frosted window
//! must not: the theme's `panel` (and every colour mixed from it) is far
//! darker than the composited glass, so an opaque fill lands on the material
//! as a near-black slab — the tab and the dock rail read as holes punched in
//! the window instead of parts of the same sheet. The same state is painted
//! here as a low-alpha wash instead, which tints whatever the backdrop made of
//! the surface. The wash colour is the theme's `text` (a lift in both schemes,
//! a darkening one in a light theme) or its `accent`, so the look stays
//! theme-driven and a theme switch still repaints everything.

use gpui::{Rgba, rgb};

use crate::theme::ThemeSnapshot;

// Wash strengths for the frosted window. They are a little stronger than the
// opaque mixes they replace: the glass already carries the desktop, so the
// tint has to read over a surface the theme does not control.
//
// The alphas (not colours) are the one thing the theme cannot express, while
// it is the kit's business: how a hover reads is interaction styling.
const HOVER_ALPHA: u8 = 0x16; // ~8.6 %
const SELECTED_ALPHA: u8 = 0x2e; // ~18 %
const ACCENT_ALPHA: u8 = 0x30; // ~19 %
const PLANE_ALPHA: u8 = 0x20; // ~12.5 %

/// A row or button hover fill.
pub fn hover(theme: &ThemeSnapshot) -> Rgba {
    opaque_or_wash(theme, theme.hover, theme.text, HOVER_ALPHA)
}

/// The selected row of a list (FILES, SEARCH, GIT, the sidebar, a picker).
pub fn selected(theme: &ThemeSnapshot) -> Rgba {
    opaque_or_wash(theme, theme.hover_strong, theme.text, SELECTED_ALPHA)
}

/// The dock rail's active button: the palette's accent selection.
pub fn accent_selected(theme: &ThemeSnapshot) -> Rgba {
    opaque_or_wash(theme, theme.selected, theme.accent, ACCENT_ALPHA)
}

/// The active tab, and any other raised plane in a tab strip.
pub fn active_plane(theme: &ThemeSnapshot) -> Rgba {
    opaque_or_wash(theme, theme.tab_active_bg, theme.text, PLANE_ALPHA)
}

fn opaque_or_wash(theme: &ThemeSnapshot, opaque: u32, wash: u32, alpha: u8) -> Rgba {
    if theme.glass().is_some() {
        theme.translucent(wash, alpha)
    } else {
        rgb(opaque)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(glass: Option<u8>) -> std::sync::Arc<ThemeSnapshot> {
        let data = cob_theme::example_theme(cob_theme::DEFAULT_THEME).expect("example theme");
        std::sync::Arc::new(ThemeSnapshot::new(data)).with_material(glass, false)
    }

    /// The solid window must paint exactly the palette's state colours; a
    /// frosted one must paint a translucent wash of the theme colour instead,
    /// or the fill covers the glass with an opaque slab.
    #[test]
    fn a_frosted_window_gets_a_wash_instead_of_an_opaque_fill() {
        let solid = theme(None);
        assert_eq!(hover(&solid), rgb(solid.hover));
        assert_eq!(selected(&solid), rgb(solid.hover_strong));
        assert_eq!(accent_selected(&solid), rgb(solid.selected));
        assert_eq!(active_plane(&solid), rgb(solid.tab_active_bg));

        let glass = theme(Some(0xae));
        for (fill, colour) in [
            (hover(&glass), glass.text),
            (selected(&glass), glass.text),
            (accent_selected(&glass), glass.accent),
            (active_plane(&glass), glass.text),
        ] {
            let expected = rgb(colour);
            assert!(
                fill.a < 1.0,
                "a frosted fill must let the glass through: {fill:?}"
            );
            assert_eq!(
                (fill.r, fill.g, fill.b),
                (expected.r, expected.g, expected.b),
                "the wash must keep the theme colour"
            );
        }
    }
}
