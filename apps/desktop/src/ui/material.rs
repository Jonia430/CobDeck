//! Material: elevation stepped by intent, and the one place a translucent
//! floating surface is composed.
//!
//! GPUI 0.2.2 paints shadows as blurred rectangles behind an element, not as
//! an outline/gradient border, so elevation is a two-layer soft shadow rather
//! than a CSS-like ladder. Every colour is derived from the active theme
//! (`ThemeSnapshot::shadow`), so a light theme gets a soft dark halo instead of
//! a hard-coded black.

use gpui::{Background, BoxShadow, Rgba, linear_color_stop, linear_gradient, point, px};

use crate::theme::{ThemeSnapshot, mix};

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
///
/// On a software renderer the wide Gaussian layers are replaced with one short
/// blur: GPUI's shadows are per-pixel analytic quads, so a 32 px ambient layer
/// around the command palette is a full extra pass over most of the window.
pub fn elevation(theme: &ThemeSnapshot, level: Elevation) -> Vec<BoxShadow> {
    elevation_for(theme, level, crate::gpu::is_software())
}

/// A side shadow for the editor drawer. The elevation routine casts downward,
/// while this surface needs to read as floating above the dimmed pane strip.
pub fn drawer_shadow(theme: &ThemeSnapshot) -> Vec<BoxShadow> {
    drawer_shadow_for(theme, crate::gpu::is_software())
}

fn drawer_shadow_for(theme: &ThemeSnapshot, software: bool) -> Vec<BoxShadow> {
    if software {
        return vec![BoxShadow {
            color: theme.shadow(0x24).into(),
            offset: point(px(-4.0), px(0.0)),
            blur_radius: px(8.0),
            spread_radius: px(0.0),
            inset: false,
        }];
    }
    vec![
        BoxShadow {
            color: theme.shadow(0x46).into(),
            offset: point(px(-10.0), px(0.0)),
            blur_radius: px(28.0),
            spread_radius: px(0.0),
            inset: false,
        },
        BoxShadow {
            color: theme.shadow(0x30).into(),
            offset: point(px(-1.0), px(0.0)),
            blur_radius: px(6.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

fn elevation_for(theme: &ThemeSnapshot, level: Elevation, software: bool) -> Vec<BoxShadow> {
    let (offset, ambient, contact, alpha) = match level {
        Elevation::Raised => (6.0, 20.0, 3.0, 0x38),
        Elevation::Floating => (10.0, 32.0, 4.0, 0x4a),
    };
    if software {
        let blur = match level {
            Elevation::Raised => 6.0,
            Elevation::Floating => 8.0,
        };
        return vec![BoxShadow {
            color: theme.shadow(alpha / 2).into(),
            offset: point(px(0.0), px(offset / 2.0)),
            blur_radius: px(blur),
            spread_radius: px(0.0),
            inset: false,
        }];
    }
    vec![
        BoxShadow {
            color: theme.shadow(alpha).into(),
            offset: point(px(0.0), px(offset)),
            blur_radius: px(ambient),
            spread_radius: px(0.0),
            inset: false,
        },
        BoxShadow {
            color: theme.shadow(alpha / 2).into(),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(contact),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

/// A panel background that lets the content behind a floating surface show
/// through slightly. Kept high (`0xf2` = 95%) so text contrast is unchanged;
/// a real blur is not available in GPUI 0.2.2.
pub const FLOATING_ALPHA: u8 = 0xf2;

/// The floating-surface background: translucent panel with a barely-there
/// vertical gradient (1% lighter at the top). This is the "frosted" cue that
/// does not need a backdrop blur — only the gradient and a highlight edge.
pub fn frosted_background(theme: &ThemeSnapshot) -> Background {
    let top = theme.translucent(mix(theme.panel, theme.text, 0.05), FLOATING_ALPHA);
    let bottom = theme.translucent(theme.panel, FLOATING_ALPHA);
    linear_gradient(
        180.0,
        linear_color_stop(top, 0.0),
        linear_color_stop(bottom, 1.0),
    )
}

/// The 1 px light line along the top edge of a floating surface. Drawn as a
/// child because GPUI borders have one colour for all four sides.
pub fn frosted_highlight(theme: &ThemeSnapshot) -> Rgba {
    theme.translucent(mix(theme.panel, theme.text, 0.18), 0x80)
}

/// The halo around a focused text field. A spread-only shadow is the closest
/// primitive to a focus ring: GPUI has no outline, and a border would replace
/// the field's own accent border.
pub fn focus_ring(theme: &ThemeSnapshot) -> Vec<BoxShadow> {
    focus_ring_for(theme, crate::gpu::is_software())
}

fn focus_ring_for(theme: &ThemeSnapshot, software: bool) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: theme.translucent(theme.accent, 0x66).into(),
        offset: point(px(0.0), px(0.0)),
        // The ring hugs the field, so its area is small; shortening the blur
        // still helps on a software renderer without losing the affordance.
        blur_radius: px(if software { 2.0 } else { 4.0 }),
        spread_radius: px(1.0),
        inset: false,
    }]
}

#[cfg(test)]
mod tests {
    use super::{Elevation, drawer_shadow_for, elevation_for, focus_ring};
    use crate::theme;
    use gpui::px;

    #[test]
    fn floating_surfaces_cast_a_larger_shadow_than_cards() {
        let snapshot = theme::snapshot();
        let raised = elevation_for(&snapshot, Elevation::Raised, false);
        let floating = elevation_for(&snapshot, Elevation::Floating, false);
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

    /// A software renderer gets one short blur instead of two wide layers:
    /// elevation must stay visible, but the per-pixel Gaussian cost is what
    /// this path cannot afford.
    #[test]
    fn software_shadows_are_one_short_blur_but_keep_the_order() {
        let snapshot = theme::snapshot();
        let raised = elevation_for(&snapshot, Elevation::Raised, true);
        let floating = elevation_for(&snapshot, Elevation::Floating, true);
        assert_eq!((raised.len(), floating.len()), (1, 1));
        assert_eq!(raised[0].blur_radius, px(6.0));
        assert_eq!(floating[0].blur_radius, px(8.0));
        assert!(floating[0].blur_radius > raised[0].blur_radius);
        assert!(raised[0].color.a > 0.0, "elevation must stay visible");
    }

    #[test]
    fn the_editor_drawer_shadow_falls_on_its_left_side() {
        let snapshot = theme::snapshot();
        let full = drawer_shadow_for(&snapshot, false);
        assert_eq!(full.len(), 2);
        assert!(full.iter().all(|shadow| shadow.offset.x < px(0.0)));

        let software = drawer_shadow_for(&snapshot, true);
        assert_eq!(software.len(), 1);
        assert!(software[0].offset.x < px(0.0));
        assert!(software[0].blur_radius <= px(8.0));
    }

    /// The focus halo is a spread-only shadow from the accent; a border would
    /// replace the field's own focus border and lose the offset.
    #[test]
    fn the_focus_ring_is_a_spread_halo_from_the_accent() {
        let ring = focus_ring(&theme::snapshot());
        assert_eq!(ring.len(), 1);
        assert_eq!(ring[0].spread_radius, px(1.0));
        assert_eq!((ring[0].color.a * 255.0).round() as u8, 0x66);
    }
}
