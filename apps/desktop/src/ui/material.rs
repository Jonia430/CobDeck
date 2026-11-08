//! Material: elevation stepped by intent, and the one place a translucent
//! floating surface is composed.
//!
//! GPUI 0.2.2 paints shadows as blurred rectangles behind an element, not as
//! an outline/gradient border, so elevation is a two-layer soft shadow rather
//! than a CSS-like ladder. Every colour is derived from the active theme
//! (`ThemeSnapshot::shadow`), so a light theme gets a soft dark halo instead of
//! a hard-coded black.

use gpui::{BoxShadow, point, px};

use crate::theme::ThemeSnapshot;

/// How far a surface is meant to float above the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elevation {
    /// Dialogs and cards: close to the surface, wide and soft.
    Raised,
    /// Dropdowns, menus and the command palette: clearly detached.
    Floating,
}

/// Soft shadows for an elevated surface. Two layers (a wide ambient one and a
/// tight contact one) read as depth without a visible hard edge.
pub fn elevation(theme: &ThemeSnapshot, level: Elevation) -> Vec<BoxShadow> {
    let (offset, ambient, contact, alpha) = match level {
        Elevation::Raised => (4.0, 14.0, 2.0, 0x2c),
        Elevation::Floating => (8.0, 24.0, 3.0, 0x3c),
    };
    vec![
        BoxShadow {
            color: theme.shadow(alpha).into(),
            offset: point(px(0.0), px(offset)),
            blur_radius: px(ambient),
            spread_radius: px(0.0),
        },
        BoxShadow {
            color: theme.shadow(alpha / 2).into(),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(contact),
            spread_radius: px(0.0),
        },
    ]
}

/// A panel background that lets the content behind a floating surface show
/// through slightly. Kept high (`0xf2` = 95%) so text contrast is unchanged;
/// a real blur is not available in GPUI 0.2.2.
pub const FLOATING_ALPHA: u8 = 0xf2;

#[cfg(test)]
mod tests {
    use super::{Elevation, elevation};
    use crate::theme;

    #[test]
    fn floating_surfaces_cast_a_larger_shadow_than_cards() {
        let snapshot = theme::snapshot();
        let raised = elevation(&snapshot, Elevation::Raised);
        let floating = elevation(&snapshot, Elevation::Floating);
        assert!(raised.len() == 2 && floating.len() == 2);
        assert!(
            floating[0].blur_radius > raised[0].blur_radius,
            "a menu must sit above a card"
        );
        assert!(floating[0].offset.y > raised[0].offset.y);
        // Shadows carry the requested opacity and come from the theme.
        let shadow = snapshot.shadow(0x40);
        assert_eq!((shadow.a * 255.0).round() as u8, 0x40);
        assert!(floating[0].color.a > 0.0);
    }
}
