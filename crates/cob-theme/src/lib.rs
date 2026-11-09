//! Built-in color themes, expressed as display data.
//!
//! This crate is the display layer's data model: it knows colours and how to
//! derive the full palette from a handful of core values, but nothing about
//! rendering (no `gpui`) and nothing about sessions or terminals beyond the
//! plain `cob_term::Palette`. Kernel crates must never depend on it; colours
//! reach them only as a `Palette` value.
//!
//! `Theme` is also the durable settings identifier, so the settings layer
//! depends on this crate for the enum and its stable `key()` strings.

use cob_term::{Palette as TerminalPalette, Rgb};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

mod doc;
pub use doc::{
    LoadedThemes, MOTION_MAX_MS, Material, MotionEasing, MotionSpec, SCHEMA, SyntaxColors,
    SyntaxToken, ThemeData, ThemeError, ThemeId, ThemeWarning, USER_PREFIX, UiMetrics,
    builtin_data, builtins, load_all, load_dir,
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

/// Built-in color themes. This is only the durable identifier; the palette
/// itself is derived from [`ThemeSpec`].
///
/// Serialization goes through [`Theme::key`] instead of a serde rename so the
/// default theme follows the product slug: a brand rename must not leave an
/// old name hard-coded in `settings.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    /// The built-in palette; its key is the product slug.
    #[default]
    CobDeck,
    CatppuccinMocha,
    TokyoNight,
    Dracula,
    RosePine,
    Kanagawa,
    Vesper,
    CatppuccinLatte,
    OneLight,
}

impl Theme {
    pub const ALL: [Self; 9] = [
        Self::CobDeck,
        Self::CatppuccinMocha,
        Self::TokyoNight,
        Self::Dracula,
        Self::RosePine,
        Self::Kanagawa,
        Self::Vesper,
        Self::CatppuccinLatte,
        Self::OneLight,
    ];

    /// Stable key used by `settings.json`. Kept in sync with the serde rename.
    pub fn key(self) -> &'static str {
        match self {
            Self::CobDeck => cob_brand::SLUG,
            Self::CatppuccinMocha => "catppuccin-mocha",
            Self::TokyoNight => "tokyo-night",
            Self::Dracula => "dracula",
            Self::RosePine => "rose-pine",
            Self::Kanagawa => "kanagawa",
            Self::Vesper => "vesper",
            Self::CatppuccinLatte => "catppuccin-latte",
            Self::OneLight => "one-light",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        // Settings written before the rename used the old product slug for the
        // default palette; keep loading them as the same theme. `"hive"` was
        // written by an early build that used the short name, before the slug
        // settled on `"hive-deck"`.
        if key == cob_brand::LEGACY_SLUG || key == "hive" {
            return Some(Self::CobDeck);
        }
        Self::ALL.into_iter().find(|theme| theme.key() == key)
    }
}

impl Serialize for Theme {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.key())
    }
}

impl<'de> Deserialize<'de> for Theme {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let key = String::deserialize(deserializer)?;
        Self::from_key(&key).ok_or_else(|| D::Error::unknown_variant(&key, &[]))
    }
}

/// A built-in theme described by a handful of core colors. Surface, hover,
/// border and terminal colors are derived from these so every theme stays
/// internally consistent without hand-tuning dozens of tokens.
#[derive(Clone, Copy, Debug)]
pub struct ThemeSpec {
    pub theme: Theme,
    pub name: &'static str,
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
    /// ANSI red, green, yellow, blue, magenta, cyan.
    pub ansi: [u32; 6],
}

impl ThemeSpec {
    pub fn palette(&self) -> UiPalette {
        derive_palette(&PaletteInputs {
            scheme: self.scheme,
            bg: self.bg,
            panel: self.panel,
            panel_alt: self.panel_alt,
            surface: self.surface,
            border: self.border,
            text: self.text,
            muted: self.muted,
            accent: self.accent,
            danger: self.danger,
            warn: self.warn,
            info: self.info,
            success: self.ansi[1],
            ansi: self.ansi,
        })
    }
}

/// Inputs shared by the built-in catalogue and the TOML theme model. Keeping
/// the derivation in one function is what guarantees that a theme file resolves
/// to exactly the same palette as the built-in Rust catalogue.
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
    /// Resolved success colour; the built-in catalogue uses ANSI green.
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

pub const CATALOG: [ThemeSpec; 9] = [
    ThemeSpec {
        theme: Theme::CobDeck,
        name: cob_brand::NAME,
        scheme: Scheme::Dark,
        bg: 0x0a0e14,
        panel: 0x111823,
        panel_alt: 0x172031,
        surface: 0x1f2b3d,
        border: 0x263246,
        text: 0xe4e9f0,
        muted: 0x8d99aa,
        accent: 0x5eead4,
        danger: 0xff7a85,
        warn: 0xf2c077,
        info: 0x7cc4ff,
        ansi: [0xff7a85, 0x8be9a8, 0xf2c077, 0x7cb8ff, 0xc9a7ff, 0x5eead4],
    },
    ThemeSpec {
        theme: Theme::CatppuccinMocha,
        name: "Catppuccin Mocha",
        scheme: Scheme::Dark,
        bg: 0x11111b,
        panel: 0x1e1e2e,
        panel_alt: 0x181825,
        surface: 0x313244,
        border: 0x45475a,
        text: 0xcdd6f4,
        muted: 0xa6adc8,
        accent: 0xcba6f7,
        danger: 0xf38ba8,
        warn: 0xf9e2af,
        info: 0x89b4fa,
        ansi: [0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xcba6f7, 0x94e2d5],
    },
    ThemeSpec {
        theme: Theme::TokyoNight,
        name: "Tokyo Night",
        scheme: Scheme::Dark,
        bg: 0x16161e,
        panel: 0x1a1b26,
        panel_alt: 0x1f2335,
        surface: 0x24283b,
        border: 0x2f3549,
        text: 0xc0caf5,
        muted: 0x737aa2,
        accent: 0x7aa2f7,
        danger: 0xf7768e,
        warn: 0xe0af68,
        info: 0x7dcfff,
        ansi: [0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff],
    },
    ThemeSpec {
        theme: Theme::Dracula,
        name: "Dracula",
        scheme: Scheme::Dark,
        bg: 0x191a21,
        panel: 0x282a36,
        panel_alt: 0x21222c,
        surface: 0x343746,
        border: 0x44475a,
        text: 0xf8f8f2,
        muted: 0x8a93bd,
        accent: 0xbd93f9,
        danger: 0xff5555,
        warn: 0xf1fa8c,
        info: 0x8be9fd,
        ansi: [0xff5555, 0x50fa7b, 0xf1fa8c, 0x8be9fd, 0xbd93f9, 0xff79c6],
    },
    ThemeSpec {
        theme: Theme::RosePine,
        name: "Rosé Pine",
        scheme: Scheme::Dark,
        bg: 0x191724,
        panel: 0x1f1d2e,
        panel_alt: 0x26233a,
        surface: 0x2a273f,
        border: 0x403d52,
        text: 0xe0def4,
        muted: 0x908caa,
        accent: 0xc4a7e7,
        danger: 0xeb6f92,
        warn: 0xf6c177,
        info: 0x9ccfd8,
        ansi: [0xeb6f92, 0x31748f, 0xf6c177, 0x9ccfd8, 0xc4a7e7, 0xebbcba],
    },
    ThemeSpec {
        theme: Theme::Kanagawa,
        name: "Kanagawa",
        scheme: Scheme::Dark,
        bg: 0x16161d,
        panel: 0x1f1f28,
        panel_alt: 0x2a2a37,
        surface: 0x363646,
        border: 0x54546d,
        text: 0xdcd7ba,
        muted: 0x727169,
        accent: 0x7e9cd8,
        danger: 0xe46876,
        warn: 0xe6c384,
        info: 0x7fb4ca,
        ansi: [0xe46876, 0x98bb6c, 0xe6c384, 0x7e9cd8, 0x957fb8, 0x7fb4ca],
    },
    ThemeSpec {
        theme: Theme::Vesper,
        name: "Vesper",
        scheme: Scheme::Dark,
        bg: 0x101010,
        panel: 0x161616,
        panel_alt: 0x1c1c1c,
        surface: 0x232323,
        border: 0x2a2a2a,
        text: 0xffffff,
        muted: 0xa0a0a0,
        accent: 0xffc799,
        danger: 0xff8080,
        warn: 0xffd7a8,
        info: 0x99ffe4,
        ansi: [0xff8080, 0x99ffe4, 0xffd7a8, 0xa0b8ff, 0xffa0d0, 0x99ffe4],
    },
    ThemeSpec {
        theme: Theme::CatppuccinLatte,
        name: "Catppuccin Latte",
        scheme: Scheme::Light,
        bg: 0xeff1f5,
        panel: 0xe6e9ef,
        panel_alt: 0xdce0e8,
        surface: 0xccd0da,
        border: 0xbcc0cc,
        text: 0x4c4f69,
        muted: 0x6c6f85,
        accent: 0x8839ef,
        danger: 0xd20f39,
        warn: 0xdf8e1d,
        info: 0x1e66f5,
        ansi: [0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0x8839ef, 0x179299],
    },
    ThemeSpec {
        theme: Theme::OneLight,
        name: "One Light",
        scheme: Scheme::Light,
        bg: 0xfafafa,
        panel: 0xf0f0f1,
        panel_alt: 0xe5e5e6,
        surface: 0xdcdcdc,
        border: 0xc9c9c9,
        text: 0x383a42,
        muted: 0x696c77,
        accent: 0x4078f2,
        danger: 0xe45649,
        warn: 0xc18401,
        info: 0x0184bc,
        ansi: [0xe45649, 0x50a14f, 0xc18401, 0x4078f2, 0xa626a4, 0x0997b3],
    },
];

pub fn spec(theme: Theme) -> &'static ThemeSpec {
    CATALOG
        .iter()
        .find(|spec| spec.theme == theme)
        .unwrap_or(&CATALOG[0])
}

pub fn name(theme: Theme) -> &'static str {
    spec(theme).name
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
        let palette = spec(Theme::CobDeck).palette();
        assert_eq!(Tone::Accent.color(&palette), palette.accent);
        assert_eq!(Tone::Danger.color(&palette), palette.danger);
        assert_eq!(Tone::Warn.color(&palette), palette.warn);
        assert_eq!(Tone::Info.color(&palette), palette.info);
        assert_eq!(Tone::Success.color(&palette), palette.success_text);
        assert_eq!(Tone::Muted.color(&palette), palette.muted);
        assert_eq!(Tone::Faint.color(&palette), palette.faint);
        assert_eq!(tone_color(&palette, Tone::Custom(0x123456)), 0x123456);
    }

    #[test]
    fn omitted_syntax_colours_are_derived_from_the_palette() {
        // No built-in theme writes a `[syntax]` section, so every built-in gets
        // the derived defaults: a token always has a colour to paint with.
        for data in builtins().themes {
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
    fn every_builtin_theme_resolves_to_itself() {
        for theme in Theme::ALL {
            assert_eq!(spec(theme).theme, theme);
        }
    }

    #[test]
    fn palettes_have_readable_contrast() {
        for theme in builtins().themes {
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
        for theme in builtins().themes {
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
        for theme in builtins().themes {
            let palette = &theme.palette;
            assert_eq!(palette.terminal.background, Rgb::from_hex(palette.bg));
            assert_eq!(palette.terminal.foreground, Rgb::from_hex(palette.text));
        }
    }

    #[test]
    fn light_terminal_palette_stays_readable() {
        for theme in builtins()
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
