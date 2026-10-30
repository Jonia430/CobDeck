//! Built-in color themes and the process-wide active palette.
//!
//! Every painted color in the application goes through this module, so a theme
//! switch repaints the whole shell — panels, editor, dialogs and the terminal
//! ANSI palette — without restarting anything.

use std::sync::{LazyLock, RwLock};

use cob_config::Theme;
use cob_term::{Palette as TerminalPalette, Rgb};
use gpui::Rgba;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Dark,
    Light,
}

impl Scheme {
    fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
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
        let dark = self.scheme.is_dark();
        let bg = self.bg;
        let panel = self.panel;
        let text = self.text;
        let muted = self.muted;
        let accent = self.accent;

        let hover = mix(panel, text, if dark { 0.06 } else { 0.05 });
        let hover_strong = mix(panel, text, if dark { 0.12 } else { 0.10 });
        let selected = mix(panel, text, if dark { 0.10 } else { 0.08 });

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
        let success = self.ansi[1];
        let diff_added_bg = mix(panel, success, if dark { 0.15 } else { 0.13 });
        let diff_removed_bg = mix(panel, self.danger, if dark { 0.16 } else { 0.13 });
        let diff_added_highlight_bg = mix(panel, success, if dark { 0.42 } else { 0.30 });
        let diff_removed_highlight_bg = mix(panel, self.danger, if dark { 0.44 } else { 0.30 });

        UiPalette {
            bg,
            panel,
            panel_alt: self.panel_alt,
            editor_bg: mix(bg, panel, 0.45),
            input_bg: self.surface,
            hover,
            hover_strong,
            selected,
            selection_bg: mix(panel, accent, if dark { 0.28 } else { 0.22 }),
            tab_active_bg: mix(panel, text, 0.05),
            tab_inactive_bg: mix(panel, bg, 0.45),
            border: self.border,
            border_soft: mix(self.border, text, 0.06),
            border_strong: mix(self.border, text, 0.18),
            separator: mix(self.border, text, 0.10),
            text,
            text_secondary: mix(text, muted, 0.35),
            muted,
            faint: mix(muted, bg, 0.28),
            dim: mix(muted, bg, 0.42),
            disabled: mix(muted, bg, 0.55),
            accent,
            accent_hover: mix(panel, accent, if dark { 0.18 } else { 0.20 }),
            accent_bg: mix(panel, accent, if dark { 0.10 } else { 0.12 }),
            accent_bg_dim: mix(panel, accent, 0.06),
            accent_border: mix(panel, accent, 0.30),
            accent_border_strong: mix(panel, accent, 0.45),
            danger: self.danger,
            danger_text: mix(self.danger, text, 0.50),
            danger_bg: mix(panel, self.danger, 0.15),
            danger_border: mix(panel, self.danger, 0.40),
            warn: self.warn,
            warn_bg: mix(panel, self.warn, 0.15),
            success_text: mix(success, text, 0.35),
            diff_added_bg,
            diff_removed_bg,
            diff_added_highlight_bg,
            diff_removed_highlight_bg,
            info: self.info,
            overlay: with_alpha(bg, 0xcc),
            terminal: TerminalPalette {
                ansi: [
                    Rgb::from_hex(ansi_black),
                    Rgb::from_hex(self.ansi[0]),
                    Rgb::from_hex(self.ansi[1]),
                    Rgb::from_hex(self.ansi[2]),
                    Rgb::from_hex(self.ansi[3]),
                    Rgb::from_hex(self.ansi[4]),
                    Rgb::from_hex(self.ansi[5]),
                    Rgb::from_hex(ansi_white),
                    Rgb::from_hex(ansi_bright_black),
                    Rgb::from_hex(mix(self.ansi[0], text, 0.30)),
                    Rgb::from_hex(mix(self.ansi[1], text, 0.30)),
                    Rgb::from_hex(mix(self.ansi[2], text, 0.30)),
                    Rgb::from_hex(mix(self.ansi[3], text, 0.30)),
                    Rgb::from_hex(mix(self.ansi[4], text, 0.30)),
                    Rgb::from_hex(mix(self.ansi[5], text, 0.30)),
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
}

pub const CATALOG: [ThemeSpec; 14] = [
    ThemeSpec {
        theme: Theme::CobDeck,
        name: cob_brand::NAME,
        scheme: Scheme::Dark,
        bg: 0x080a0d,
        panel: 0x0d1117,
        panel_alt: 0x111821,
        surface: 0x141b24,
        border: 0x1c2430,
        text: 0xd6dbe2,
        muted: 0x8b95a5,
        accent: 0xc8f56a,
        danger: 0xff6b6b,
        warn: 0xf0b866,
        info: 0x7cc4ff,
        ansi: [0xff6b6b, 0x8bd49c, 0xe6c07b, 0x7aa2f7, 0xbb9af7, 0x7dcfff],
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
        theme: Theme::Nord,
        name: "Nord",
        scheme: Scheme::Dark,
        bg: 0x242933,
        panel: 0x2e3440,
        panel_alt: 0x353c4a,
        surface: 0x3b4252,
        border: 0x4c566a,
        text: 0xeceff4,
        muted: 0xa3aab8,
        accent: 0x88c0d0,
        danger: 0xbf616a,
        warn: 0xebcb8b,
        info: 0x81a1c1,
        ansi: [0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0],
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
        theme: Theme::GruvboxDark,
        name: "Gruvbox Dark",
        scheme: Scheme::Dark,
        bg: 0x1d2021,
        panel: 0x282828,
        panel_alt: 0x32302f,
        surface: 0x3c3836,
        border: 0x504945,
        text: 0xebdbb2,
        muted: 0xa89984,
        accent: 0xb8bb26,
        danger: 0xfb4934,
        warn: 0xfabd2f,
        info: 0x83a598,
        ansi: [0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c],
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
        theme: Theme::SolarizedDark,
        name: "Solarized Dark",
        scheme: Scheme::Dark,
        bg: 0x002b36,
        panel: 0x073642,
        panel_alt: 0x0a3d4a,
        surface: 0x0f4b59,
        border: 0x586e75,
        text: 0x93a1a1,
        muted: 0x657b83,
        accent: 0x2aa198,
        danger: 0xdc322f,
        warn: 0xb58900,
        info: 0x268bd2,
        ansi: [0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0x6c71c4, 0x2aa198],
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
        theme: Theme::SolarizedLight,
        name: "Solarized Light",
        scheme: Scheme::Light,
        bg: 0xfdf6e3,
        panel: 0xeee8d5,
        panel_alt: 0xe6dfc8,
        surface: 0xddd6c1,
        border: 0xcfc8b1,
        text: 0x657b83,
        muted: 0x839496,
        accent: 0x2aa198,
        danger: 0xdc322f,
        warn: 0xb58900,
        info: 0x268bd2,
        ansi: [0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0x6c71c4, 0x2aa198],
    },
    ThemeSpec {
        theme: Theme::GruvboxLight,
        name: "Gruvbox Light",
        scheme: Scheme::Light,
        bg: 0xfbf1c7,
        panel: 0xf2e5bc,
        panel_alt: 0xebdbb2,
        surface: 0xe0d3aa,
        border: 0xd5c4a1,
        text: 0x3c3836,
        muted: 0x7c6f64,
        accent: 0x79740e,
        danger: 0x9d0006,
        warn: 0xb57614,
        info: 0x076678,
        ansi: [0x9d0006, 0x79740e, 0xb57614, 0x076678, 0x8f3f71, 0x427b58],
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

#[derive(Clone, Debug)]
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
    pub overlay: Rgba,
    pub terminal: TerminalPalette,
}

struct ActiveTheme {
    ui: UiPalette,
    terminal: TerminalPalette,
}

impl ActiveTheme {
    fn new(theme: Theme) -> Self {
        let palette = spec(theme).palette();
        Self {
            terminal: palette.terminal.clone(),
            ui: palette,
        }
    }
}

static ACTIVE: LazyLock<RwLock<ActiveTheme>> =
    LazyLock::new(|| RwLock::new(ActiveTheme::new(Theme::CobDeck)));

fn read() -> std::sync::RwLockReadGuard<'static, ActiveTheme> {
    ACTIVE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Apply a built-in theme to every subsequent paint. Cheap enough to call on a
/// card click / hover preview.
pub fn set_theme(theme: Theme) {
    *ACTIVE
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = ActiveTheme::new(theme);
}

pub fn terminal_palette() -> TerminalPalette {
    read().terminal.clone()
}

pub fn overlay() -> Rgba {
    read().ui.overlay
}

/// Translucent panel used by floating terminal search / overlays.
pub fn panel_overlay() -> Rgba {
    with_alpha(read().ui.panel, 0xf0)
}

/// Translucent window background used by the "process exited" badge.
pub fn bg_overlay() -> Rgba {
    with_alpha(read().ui.bg, 0xe0)
}

macro_rules! accessors {
    ($($name:ident),* $(,)?) => {
        $(
            pub fn $name() -> u32 {
                read().ui.$name
            }
        )*
    };
}

accessors!(
    bg,
    panel,
    panel_alt,
    editor_bg,
    input_bg,
    hover,
    hover_strong,
    selected,
    selection_bg,
    tab_active_bg,
    tab_inactive_bg,
    border,
    border_soft,
    border_strong,
    separator,
    text,
    text_secondary,
    muted,
    faint,
    dim,
    disabled,
    accent,
    accent_hover,
    accent_bg,
    accent_bg_dim,
    accent_border,
    accent_border_strong,
    danger,
    danger_text,
    danger_bg,
    danger_border,
    warn,
    warn_bg,
    success_text,
    diff_added_bg,
    diff_removed_bg,
    diff_added_highlight_bg,
    diff_removed_highlight_bg,
    info,
);

/// Blend two colors, `t == 0` keeping `a` and `t == 1` returning `b`. Used to
/// dim aggregated decorations (for example a directory's Git status).
pub fn blend(a: u32, b: u32, t: f32) -> u32 {
    mix(a, b, t)
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let from = ((a >> shift) & 0xff) as f32;
        let to = ((b >> shift) & 0xff) as f32;
        (from + (to - from) * t).round().clamp(0.0, 255.0) as u32
    };
    (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

fn with_alpha(hex: u32, alpha: u8) -> Rgba {
    Rgba {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a: alpha as f32 / 255.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_theme_resolves_to_itself() {
        for theme in Theme::ALL {
            assert_eq!(spec(theme).theme, theme);
        }
    }

    #[test]
    fn palettes_have_readable_contrast() {
        for spec in CATALOG {
            let palette = spec.palette();
            assert!(
                contrast(palette.text, palette.bg) >= 4.0,
                "{} text/background contrast is too low",
                spec.name
            );
            assert!(
                contrast(palette.muted, palette.bg) >= 2.2,
                "{} muted/background contrast is too low",
                spec.name
            );
            assert_ne!(
                palette.bg, palette.panel,
                "{} has no panel separation",
                spec.name
            );
        }
    }

    #[test]
    fn terminal_background_matches_window_background() {
        for spec in CATALOG {
            let palette = spec.palette();
            assert_eq!(palette.terminal.background, Rgb::from_hex(spec.bg));
            assert_eq!(palette.terminal.foreground, Rgb::from_hex(spec.text));
        }
    }

    #[test]
    fn light_terminal_palette_stays_readable() {
        for spec in CATALOG.iter().filter(|spec| spec.scheme == Scheme::Light) {
            let palette = spec.palette();
            let black = contrast(rgb_u32(palette.terminal.ansi[0]), spec.bg);
            let white = contrast(rgb_u32(palette.terminal.ansi[7]), spec.bg);
            assert!(
                black >= 4.0,
                "{} ANSI black is too light on its background",
                spec.name
            );
            assert!(
                white >= 1.8,
                "{} ANSI white is too close to its background",
                spec.name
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
