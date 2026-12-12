//! Theme files, parsed into display data.
//!
//! This crate is the display layer's data model: it knows colours and how to
//! derive the full palette from a handful of core values, but nothing about
//! rendering (no `gpui`) and nothing about sessions or terminals beyond the
//! plain `cob_term_core::Palette`. Kernel crates must never depend on it; colours
//! reach them only as a `Palette` value.
//!
//! Every theme is a TOML file in the theme directory; [`ThemeId`] is the file
//! stem. A fresh directory is seeded with the embedded example files.

use cob_term_core::{Palette as TerminalPalette, Rgb};

mod doc;
pub use cob_brand::{DEFAULT_THEME, ThemeId};
pub use doc::{
    LoadedThemes, MOTION_MAX_MS, Material, MotionEasing, MotionSpec, SCHEMA, SyntaxColors,
    SyntaxToken, ThemeData, ThemeError, ThemeWarning, UiMetrics, ensure_examples, example_theme,
    example_themes, load_dir, restore_examples,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Dark,
    Light,
}

impl Scheme {
    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }
}

/// Inputs for the TOML theme model. Keeping the derivation in one function is
/// what guarantees that every theme file resolves consistently.
pub(crate) struct PaletteInputs {
    pub scheme: Scheme,
    pub bg: u32,
    pub panel: u32,
    pub panel_alt: u32,
    pub surface: u32,
    pub border: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub danger: u32,
    pub warn: u32,
    pub info: u32,
    pub success: u32,
    /// ANSI red, green, yellow, blue, magenta, cyan.
    pub ansi: [u32; 6],
}

pub(crate) fn derive_palette(input: &PaletteInputs) -> UiPalette {
    let dark = input.scheme.is_dark();
    let bg = input.bg;
    let panel = input.panel;
    let text = input.text;
    let muted = input.muted;
    let accent = input.accent;

    // Hover is a neutral lift; selection is an accent wash. They used to be a
    // neutral 6% and 10% — 4% apart, so a chosen row read as "a bit more
    // hovered" instead of "chosen". One is now hue, the other luminance.
    let hover = mix(panel, text, if dark { 0.055 } else { 0.045 });
    let hover_strong = mix(panel, text, if dark { 0.105 } else { 0.090 });
    let selected = mix(panel, accent, 0.18);

    let bright_foreground = if dark {
        mix(text, 0xffffff, 0.30)
    } else {
        mix(text, 0x000000, 0.20)
    };
    // On a light background ANSI black must be dark, and ANSI white should
    // stay a readable grey instead of washing out into the background.
    let ansi_black = if dark {
        mix(bg, text, 0.16)
    } else {
        mix(text, 0x000000, 0.25)
    };
    let ansi_white = if dark {
        mix(text, bg, 0.22)
    } else {
        mix(text, bg, 0.35)
    };
    let ansi_bright_black = if dark {
        mix(muted, bg, 0.35)
    } else {
        mix(muted, bg, 0.25)
    };
    let success = input.success;
    let diff_added_bg = mix(panel, success, if dark { 0.15 } else { 0.13 });
    let diff_removed_bg = mix(panel, input.danger, if dark { 0.16 } else { 0.13 });
    let diff_added_highlight_bg = mix(panel, success, if dark { 0.42 } else { 0.30 });
    let diff_removed_highlight_bg = mix(panel, input.danger, if dark { 0.44 } else { 0.30 });

    UiPalette {
        bg,
        panel,
        panel_alt: input.panel_alt,
        // The content plane sits close to the dock panel instead of sinking
        // below it, so the editor reads as the main surface rather than a hole.
        editor_bg: mix(bg, panel, 0.75),
        input_bg: input.surface,
        hover,
        hover_strong,
        selected,
        selection_bg: mix(panel, accent, if dark { 0.30 } else { 0.24 }),
        // The active tab is the raised plane; an inactive one recedes into the
        // window background. The kit adds the accent indicator on top.
        tab_active_bg: input.panel_alt,
        tab_inactive_bg: mix(panel, bg, 0.55),
        border: input.border,
        // Quiet by default, clear only where a boundary matters: 1px lines on
        // every edge are what made the shell read as a wireframe.
        border_soft: mix(input.border, panel, 0.42),
        border_strong: mix(input.border, text, 0.22),
        separator: mix(input.border, panel, 0.62),
        text,
        text_secondary: mix(text, muted, 0.35),
        muted,
        faint: mix(muted, bg, 0.28),
        dim: mix(muted, bg, 0.42),
        disabled: mix(muted, bg, 0.55),
        accent,
        accent_hover: mix(accent, text, if dark { 0.16 } else { 0.10 }),
        accent_bg: mix(panel, accent, if dark { 0.16 } else { 0.14 }),
        accent_bg_dim: mix(panel, accent, 0.08),
        accent_border: mix(panel, accent, 0.40),
        accent_border_strong: mix(panel, accent, 0.62),
        danger: input.danger,
        danger_text: mix(input.danger, text, 0.50),
        danger_bg: mix(panel, input.danger, 0.16),
        danger_border: mix(panel, input.danger, 0.42),
        warn: input.warn,
        warn_bg: mix(panel, input.warn, 0.15),
        success_text: mix(success, text, 0.35),
        diff_added_bg,
        diff_removed_bg,
        diff_added_highlight_bg,
        diff_removed_highlight_bg,
        info: input.info,
        // The modal scrim is the window background plus alpha; the renderer
        // applies the alpha so this crate stays free of `gpui` types.
        overlay: bg,
        terminal: TerminalPalette {
            ansi: [
                Rgb::from_hex(ansi_black),
                Rgb::from_hex(input.ansi[0]),
                Rgb::from_hex(input.ansi[1]),
                Rgb::from_hex(input.ansi[2]),
                Rgb::from_hex(input.ansi[3]),
                Rgb::from_hex(input.ansi[4]),
                Rgb::from_hex(input.ansi[5]),
                Rgb::from_hex(ansi_white),
                Rgb::from_hex(ansi_bright_black),
                Rgb::from_hex(mix(input.ansi[0], text, 0.30)),
                Rgb::from_hex(mix(input.ansi[1], text, 0.30)),
                Rgb::from_hex(mix(input.ansi[2], text, 0.30)),
                Rgb::from_hex(mix(input.ansi[3], text, 0.30)),
                Rgb::from_hex(mix(input.ansi[4], text, 0.30)),
                Rgb::from_hex(mix(input.ansi[5], text, 0.30)),
                Rgb::from_hex(text),
            ],
            foreground: Rgb::from_hex(text),
            background: Rgb::from_hex(bg),
            cursor: Rgb::from_hex(accent),
            bright_foreground: Rgb::from_hex(bright_foreground),
            dim_foreground: Rgb::from_hex(muted),
            dim_background: Rgb::from_hex(mix(bg, panel, 0.50)),
        },
    }
}

/// The resolved UI palette for a theme. Every value is plain RGB; the renderer
/// converts it to its own colour type, so this crate never depends on `gpui`.
#[derive(Clone, Debug, PartialEq)]
pub struct UiPalette {
    pub bg: u32,
    pub panel: u32,
    pub panel_alt: u32,
    pub editor_bg: u32,
    pub input_bg: u32,
    pub hover: u32,
    pub hover_strong: u32,
    pub selected: u32,
    /// Text-selection background; stronger and more saturated than `selected`
    /// so a dragged selection is unmistakable.
    pub selection_bg: u32,
    pub tab_active_bg: u32,
    pub tab_inactive_bg: u32,
    pub border: u32,
    pub border_soft: u32,
    pub border_strong: u32,
    pub separator: u32,
    pub text: u32,
    pub text_secondary: u32,
    pub muted: u32,
    pub faint: u32,
    pub dim: u32,
    pub disabled: u32,
    pub accent: u32,
    pub accent_hover: u32,
    pub accent_bg: u32,
    pub accent_bg_dim: u32,
    pub accent_border: u32,
    pub accent_border_strong: u32,
    pub danger: u32,
    pub danger_text: u32,
    pub danger_bg: u32,
    pub danger_border: u32,
    pub warn: u32,
    pub warn_bg: u32,
    pub success_text: u32,
    pub diff_added_bg: u32,
    pub diff_removed_bg: u32,
    pub diff_added_highlight_bg: u32,
    pub diff_removed_highlight_bg: u32,
    pub info: u32,
    /// RGB of the modal scrim. The renderer applies alpha.
    pub overlay: u32,
    pub terminal: TerminalPalette,
}

impl UiPalette {
    /// The text-selection fill for a surface that is (`frosted`) or is not
    /// translucent.
    ///
    /// On an opaque plane the selection has no translucent surface to separate
    /// it from the terminal/editor background, so the theme's own fill is
    /// pushed further toward the accent. A frosted plane keeps the theme's
    /// value: the translucency already lifts the selection off what is behind
    /// it, and strengthening it there would only darken the text on top.
    pub fn selection_fill(&self, frosted: bool) -> u32 {
        if frosted {
            self.selection_bg
        } else {
            mix(self.selection_bg, self.accent, 0.35)
        }
    }
}

/// A semantic colour role.
///
/// Models that outlive a frame (file rows, badges, session rows) store a tone
/// instead of a resolved RGB value, so switching themes repaints them without
/// rebuilding the model. `Custom` is the one escape hatch, for a colour that
/// is data rather than theme: a user-configured file badge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tone {
    Accent,
    Danger,
    Warn,
    Info,
    Success,
    Muted,
    Faint,
    /// A colour that does not come from the theme (user data or a brand
    /// colour). Stored as RGB because there is nothing to resolve.
    Custom(u32),
}

impl Tone {
    /// The RGB this tone paints with under `palette`.
    pub fn color(self, palette: &UiPalette) -> u32 {
        tone_color(palette, self)
    }
}

/// Resolve a [`Tone`] against a palette. Free-function form for call sites
/// that already hold `&UiPalette`.
pub fn tone_color(palette: &UiPalette, tone: Tone) -> u32 {
    match tone {
        Tone::Accent => palette.accent,
        Tone::Danger => palette.danger,
        Tone::Warn => palette.warn,
        Tone::Info => palette.info,
        Tone::Success => palette.success_text,
        Tone::Muted => palette.muted,
        Tone::Faint => palette.faint,
        Tone::Custom(rgb) => rgb,
    }
}

/// Blend two colors, `t == 0` keeping `a` and `t == 1` returning `b`.
pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let from = ((a >> shift) & 0xff) as f32;
        let to = ((b >> shift) & 0xff) as f32;
        (from + (to - from) * t).round().clamp(0.0, 255.0) as u32
    };
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tones_resolve_from_the_palette_and_pass_custom_through() {
        let palette = example_theme("cobdeck").expect("example theme").palette;
        assert_eq!(Tone::Accent.color(&palette), palette.accent);
        assert_eq!(Tone::Danger.color(&palette), palette.danger);
        assert_eq!(Tone::Warn.color(&palette), palette.warn);
        assert_eq!(Tone::Info.color(&palette), palette.info);
        assert_eq!(Tone::Success.color(&palette), palette.success_text);
        assert_eq!(Tone::Muted.color(&palette), palette.muted);
        assert_eq!(Tone::Faint.color(&palette), palette.faint);
        assert_eq!(tone_color(&palette, Tone::Custom(0x123456)), 0x123456);
    }

    /// The selection must be distinguishable from the terminal background on
    /// every built-in theme, and never weaker on an opaque plane than on a
    /// frosted one. The weakest built-in (One Light) sits just above 2:1, which
    /// is already stronger than the usual editor selection highlight; the
    /// threshold guards against a future palette making it disappear.
    #[test]
    fn selection_fill_stays_visible_on_the_terminal_background() {
        for data in example_themes().themes {
            let palette = &data.palette;
            let bg = rgb_u32(palette.terminal.background);
            let frosted = contrast(palette.selection_fill(true), bg);
            let opaque = contrast(palette.selection_fill(false), bg);
            assert!(
                opaque > frosted,
                "{}: an opaque plane must strengthen the selection \
                 (frosted {frosted:.2}, opaque {opaque:.2})",
                data.name
            );
            assert!(
                opaque >= 1.8,
                "{}: selection is too close to the terminal background \
                 (contrast {opaque:.2})",
                data.name
            );
        }
    }

    #[test]
    fn a_solid_surface_strengthens_the_selection_towards_the_accent() {
        // Every built-in theme must keep a selection that stands out on an
        // opaque background: the frosted fill is moved toward the accent, and
        // the two differ exactly when the theme's accent differs from the fill.
        for data in example_themes().themes {
            let palette = &data.palette;
            assert_eq!(palette.selection_fill(true), palette.selection_bg);
            assert_eq!(
                palette.selection_fill(false),
                mix(palette.selection_bg, palette.accent, 0.35),
                "{}",
                data.name
            );
        }
    }

    #[test]
    fn omitted_syntax_colours_are_derived_from_the_palette() {
        // No example theme writes a `[syntax]` section, so every example gets
        // the derived defaults: a token always has a colour to paint with.
        for data in example_themes().themes {
            let palette = &data.palette;
            assert_eq!(data.syntax.keyword, palette.accent, "{}", data.name);
            assert_eq!(data.syntax.comment, palette.muted, "{}", data.name);
            assert_eq!(data.syntax.invalid, palette.danger, "{}", data.name);
            assert_eq!(
                data.syntax.string,
                rgb_u32(palette.terminal.ansi[2]),
                "{}",
                data.name
            );
        }
    }

    #[test]
    fn palettes_have_readable_contrast() {
        for theme in example_themes().themes {
            let palette = &theme.palette;
            assert!(
                contrast(palette.text, palette.bg) >= 4.0,
                "{} text/background contrast is too low",
                theme.name
            );
            assert!(
                contrast(palette.muted, palette.bg) >= 2.2,
                "{} muted/background contrast is too low",
                theme.name
            );
            assert_ne!(
                palette.bg, palette.panel,
                "{} has no panel separation",
                theme.name
            );
        }
    }

    /// Selection must read as "chosen", not as "a little more hovered". The
    /// two states used to be neutral tints 4 % apart; selection is now an
    /// accent wash, so a row cannot lose its state when the pointer moves.
    #[test]
    fn selection_is_distinct_from_hover() {
        fn distance(a: u32, b: u32) -> f32 {
            let channel = |shift: u32| ((a >> shift) & 0xff) as f32 - ((b >> shift) & 0xff) as f32;
            (channel(16).powi(2) + channel(8).powi(2) + channel(0).powi(2)).sqrt()
        }
        for theme in example_themes().themes {
            let palette = &theme.palette;
            assert!(
                distance(palette.selected, palette.hover) > 24.0,
                "{} selection is too close to hover",
                theme.name
            );
        }
    }

    #[test]
    fn terminal_background_matches_window_background() {
        for theme in example_themes().themes {
            let palette = &theme.palette;
            assert_eq!(palette.terminal.background, Rgb::from_hex(palette.bg));
            assert_eq!(palette.terminal.foreground, Rgb::from_hex(palette.text));
        }
    }

    #[test]
    fn light_terminal_palette_stays_readable() {
        for theme in example_themes()
            .themes
            .into_iter()
            .filter(|theme| theme.scheme == Scheme::Light)
        {
            let palette = &theme.palette;
            let black = contrast(rgb_u32(palette.terminal.ansi[0]), palette.bg);
            let white = contrast(rgb_u32(palette.terminal.ansi[7]), palette.bg);
            assert!(
                black >= 4.0,
                "{} ANSI black is too light on its background",
                theme.name
            );
            assert!(
                white >= 1.8,
                "{} ANSI white is too close to its background",
                theme.name
            );
        }
    }

    fn rgb_u32(color: Rgb) -> u32 {
        ((color.r as u32) << 16) | ((color.g as u32) << 8) | color.b as u32
    }

    fn contrast(a: u32, b: u32) -> f32 {
        fn luminance(hex: u32) -> f32 {
            let channel = |shift: u32| {
                let value = ((hex >> shift) & 0xff) as f32 / 255.0;
                if value <= 0.03928 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        }
        let (bright, dark) = {
            let (a, b) = (luminance(a), luminance(b));
            if a > b { (a, b) } else { (b, a) }
        };
        (bright + 0.05) / (dark + 0.05)
    }
}
