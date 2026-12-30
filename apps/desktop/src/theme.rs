//! Theme packages for the 1.0 shell.
//!
//! One JSON file per theme under `themes/`; `build.rs` embeds every file, so a
//! new built-in theme is a data-only change. A package carries two halves that
//! must stay together:
//!
//! * `chrome` is a gpui-kit `ThemeConfig`, which styles the whole component
//!   library (title bar, sidebar, tabs, dialogs, lists, inputs);
//! * `terminal` is the terminal's own palette: the 16 ANSI colours plus the
//!   foreground, background, cursor and selection, none of which gpui-kit has
//!   a concept of.
//!
//! `Prefs.theme` stores the package id. Only data decides what a theme looks
//! like, and switching themes goes through [`ThemePackage::apply`], the one
//! place that pushes a package into the gpui-kit global.

use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use cob_term_core::{Palette, Rgb};
use gpui_kit::component::highlighter::HighlightTheme;
use gpui_kit::component::{Colorize as _, Theme, ThemeConfig, ThemeMode};
use gpui_kit::{App, Hsla, SharedString, px};
use serde::Deserialize;

include!(concat!(env!("OUT_DIR"), "/themes_generated.rs"));

/// The theme a fresh install opens with. It must be one of the built-ins.
pub const DEFAULT_THEME_ID: &str = "tide";

/// Parsed built-in packages, ordered by their data's `order` field.
static CATALOG: LazyLock<Vec<ThemePackage>> = LazyLock::new(|| {
    let mut themes = Vec::new();
    for source in BUILTIN_THEME_SOURCES {
        match ThemePackage::parse(source) {
            Ok(theme) => {
                if themes
                    .iter()
                    .any(|known: &ThemePackage| known.id == theme.id)
                {
                    log::error!("1.0 theme: duplicate id {:?} ignored", theme.id);
                } else {
                    themes.push(theme);
                }
            }
            Err(error) => log::error!("1.0 theme: {error}"),
        }
    }
    themes.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
    if !themes.iter().any(|theme| theme.id == DEFAULT_THEME_ID) {
        log::error!("1.0 theme: default {DEFAULT_THEME_ID:?} is missing");
    }
    themes
});

/// A theme's terminal colours, already validated and converted from the JSON
/// strings so painting never parses hex.
#[derive(Clone, Copy, Debug)]
struct TerminalColors {
    ansi: [u32; 16],
    foreground: u32,
    background: u32,
    cursor: u32,
    dim_foreground: u32,
    dim_background: u32,
    selection: u32,
}

/// One built-in theme package.
#[derive(Clone, Debug)]
pub struct ThemePackage {
    /// Stable identifier persisted in `prefs.json`.
    pub id: String,
    /// English display name.
    pub name: String,
    /// Chinese display name; empty falls back to [`Self::name`].
    pub name_zh: String,
    /// Catalog order: lower comes first in the settings list and the cycle.
    pub order: i32,
    /// Optional colour for FILES tree icons. A very bright `primary` (a neon
    /// lime, say) reads as glare at 14 px, so a package may pin a calmer
    /// accent; without one the icons follow `primary`.
    icon: Option<u32>,
    chrome: ThemeConfig,
    terminal: TerminalColors,
}

#[derive(Debug, Deserialize)]
struct RawTheme {
    id: String,
    name: String,
    #[serde(default)]
    name_zh: String,
    #[serde(default)]
    order: i32,
    #[serde(default)]
    icon: Option<String>,
    chrome: ThemeConfig,
    terminal: RawTerminal,
}

#[derive(Debug, Deserialize)]
struct RawTerminal {
    ansi: [String; 16],
    foreground: String,
    background: String,
    cursor: String,
    dim_foreground: String,
    #[serde(default)]
    dim_background: Option<String>,
    selection: String,
}

impl ThemePackage {
    fn parse(source: &str) -> Result<Self, String> {
        let raw: RawTheme = serde_json::from_str(source).map_err(|error| error.to_string())?;
        let id = raw.id.trim().to_string();
        if id.is_empty() {
            return Err("theme id is empty".to_string());
        }
        if raw.name.trim().is_empty() {
            return Err(format!("theme {id}: name is empty"));
        }
        let mut ansi = [0u32; 16];
        for (slot, value) in ansi.iter_mut().zip(raw.terminal.ansi.iter()) {
            *slot = parse_hex(value)
                .ok_or_else(|| format!("theme {id}: invalid ANSI colour {value:?}"))?;
        }
        let parse = |field: &str, value: &str| {
            parse_hex(value).ok_or_else(|| format!("theme {id}: invalid {field} colour {value:?}"))
        };
        let background = parse("terminal background", &raw.terminal.background)?;
        let terminal = TerminalColors {
            ansi,
            foreground: parse("terminal foreground", &raw.terminal.foreground)?,
            background,
            cursor: parse("terminal cursor", &raw.terminal.cursor)?,
            dim_foreground: parse("terminal dim foreground", &raw.terminal.dim_foreground)?,
            dim_background: match &raw.terminal.dim_background {
                Some(value) => parse("terminal dim background", value)?,
                None => background,
            },
            selection: parse("terminal selection", &raw.terminal.selection)?,
        };
        let mut chrome = raw.chrome;
        if chrome.name.trim().is_empty() {
            chrome.name = raw.name.clone().into();
        }
        let icon = raw
            .icon
            .as_deref()
            .map(|value| parse("icon", value))
            .transpose()?;
        Ok(Self {
            id,
            name: raw.name,
            name_zh: raw.name_zh,
            order: raw.order,
            icon,
            chrome,
            terminal,
        })
    }

    pub fn mode(&self) -> ThemeMode {
        self.chrome.mode
    }

    pub fn is_dark(&self) -> bool {
        self.mode().is_dark()
    }

    /// The display name in the requested interface language. Theme names are
    /// data, not translated UI copy: a package authors both spellings.
    pub fn label(&self, english: bool) -> &str {
        if !english && !self.name_zh.is_empty() {
            &self.name_zh
        } else {
            &self.name
        }
    }

    /// The terminal palette this package installs into every session.
    pub fn palette(&self) -> Palette {
        Palette {
            ansi: self.terminal.ansi.map(Rgb::from_hex),
            foreground: Rgb::from_hex(self.terminal.foreground),
            background: Rgb::from_hex(self.terminal.background),
            cursor: Rgb::from_hex(self.terminal.cursor),
            bright_foreground: Rgb::from_hex(self.terminal.foreground),
            dim_foreground: Rgb::from_hex(self.terminal.dim_foreground),
            dim_background: Rgb::from_hex(self.terminal.dim_background),
        }
    }

    /// The fill behind selected terminal cells. An opaque colour, because the
    /// grid paints one; the package authors it as part of the terminal half.
    pub fn selection(&self) -> u32 {
        self.terminal.selection
    }

    /// Render a sample without touching the currently installed theme.
    pub fn preview_theme(&self) -> Theme {
        let mut theme = Theme::default();
        self.apply_colors(&Rc::new(self.chrome.clone()), &mut theme);
        theme
    }

    pub fn swatch(&self) -> (Hsla, Hsla) {
        let primary = self
            .chrome
            .colors
            .primary
            .as_deref()
            .and_then(parse_hex)
            .unwrap_or(self.terminal.cursor);
        (
            gpui_kit::rgb(self.terminal.background).into(),
            gpui_kit::rgb(primary).into(),
        )
    }

    pub fn terminal_sample(&self) -> [Hsla; 4] {
        let t = self.terminal;
        [t.background, t.foreground, t.cursor, t.ansi[3]].map(|value| gpui_kit::rgb(value).into())
    }

    /// The colour of FILES tree icons. Falls back to the theme's `primary`
    /// when the package does not pin a calmer accent.
    pub fn icon_color(&self, theme: &Theme) -> Hsla {
        self.icon
            .map(|hex| gpui_kit::rgb(hex).into())
            .unwrap_or(theme.primary)
    }

    /// Push the package into the gpui-kit global. The interface and code font
    /// sizes stay user preferences, so they are applied after the package's
    /// own tokens. A package without a Zed-style highlight table takes the
    /// built-in one that matches its mode, so syntax colours never keep the
    /// previous theme's lightness.
    pub fn apply(
        &self,
        ui_font_family: SharedString,
        ui_font_size: f32,
        code_font_size: f32,
        corner_radius: usize,
        cx: &mut App,
    ) {
        let config = Rc::new(self.chrome_with_corner_radius(corner_radius));
        Theme::update(cx, |theme| {
            self.apply_colors(&config, theme);
            let selected =
                deepen_list_selection(theme.list_active, theme.foreground, theme.is_dark());
            theme.list_active = selected;
            theme.tokens.list_active.background = selected.into();
            let gutter = editor_gutter_background(theme);
            Arc::make_mut(&mut theme.highlight_theme)
                .style
                .editor_gutter_background = Some(gutter);
            theme.mono_font_family = crate::fonts::family();
            theme.font_family = ui_font_family;
            theme.font_size = px(interface_rem_size(ui_font_size));
            theme.mono_font_size = px(code_font_size);
        });
    }

    fn apply_colors(&self, config: &Rc<ThemeConfig>, theme: &mut Theme) {
        theme.apply_config(config);
        theme.focus_ring = false;
        if config.highlight.is_none() {
            theme.highlight_theme = if self.is_dark() {
                HighlightTheme::default_dark()
            } else {
                HighlightTheme::default_light()
            };
        }
    }

    /// Derive the package chrome with one user-selected corner scale. Every
    /// themed radius token changes together, including the GIT commit split
    /// button, fields, cards and the window.
    fn chrome_with_corner_radius(&self, corner_radius: usize) -> ThemeConfig {
        let mut chrome = self.chrome.clone();
        chrome.radius = Some(corner_radius);
        chrome.radius_lg = Some(corner_radius);
        chrome.window_radius = Some(corner_radius);
        chrome
    }
}

/// Keep the theme's selected-list hue, but mix it toward the foreground so the
/// active Files/Git row is not washed out against the panel background.
fn deepen_list_selection(active: Hsla, foreground: Hsla, dark: bool) -> Hsla {
    let foreground_share = if dark { 0.14 } else { 0.10 };
    foreground.mix_oklab(active, foreground_share)
}

/// Give the line-number column the editor's own colour instead of gpui-kit's
/// neutral white/black fallback. A small foreground tint keeps the column
/// distinguishable without making it read as a separate surface.
fn editor_gutter_background(theme: &Theme) -> Hsla {
    let tint = if theme.is_dark() { 0.04 } else { 0.025 };
    // `mix_oklab` gives `factor` to the receiver, so tint the theme foreground
    // into the editor base rather than placing the editor colour in front.
    theme.foreground.mix_oklab(theme.background, tint)
}

/// gpui-kit uses `text_sm` (0.875 rem) as its body size. The interface size
/// setting is that body size in pixels, so the rem base must be larger by
/// `1 / 0.875`; otherwise an interface setting of 14 renders body text at
/// 12.25 px while the terminal renders at 14 px.
fn interface_rem_size(ui_font_size: f32) -> f32 {
    ui_font_size / 0.875
}

/// Every parsed built-in package.
pub fn catalog() -> &'static [ThemePackage] {
    &CATALOG
}

pub fn get(id: &str) -> Option<&'static ThemePackage> {
    CATALOG.iter().find(|theme| theme.id == id)
}

/// The package `id` names, or the default package when it is unknown.
pub fn resolve(id: &str) -> &'static ThemePackage {
    get(id).unwrap_or_else(default_theme)
}

pub fn default_theme() -> &'static ThemePackage {
    get(DEFAULT_THEME_ID).unwrap_or_else(|| {
        CATALOG
            .first()
            .expect("the embedded theme catalog is never empty")
    })
}

fn default_for(mode: ThemeMode) -> &'static ThemePackage {
    CATALOG
        .iter()
        .find(|theme| theme.mode() == mode)
        .unwrap_or_else(default_theme)
}

/// Map a persisted value onto a package id. The pre-multi-theme shell stored
/// the literal `深色` / `浅色` (or `dark` / `light`); those load as the first
/// package of that mode instead of falling back to the default.
pub fn normalize_id(value: &str) -> String {
    match value {
        "深色" | "dark" | "Dark" => default_for(ThemeMode::Dark).id.clone(),
        "浅色" | "light" | "Light" => default_for(ThemeMode::Light).id.clone(),
        value if get(value).is_some() => value.to_string(),
        _ => DEFAULT_THEME_ID.to_string(),
    }
}

fn parse_hex(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#').unwrap_or(value);
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_theme_parses_and_is_unique() {
        assert!(!BUILTIN_THEME_SOURCES.is_empty());
        for (index, source) in BUILTIN_THEME_SOURCES.iter().enumerate() {
            ThemePackage::parse(source).unwrap_or_else(|error| panic!("theme {index}: {error}"));
        }
        assert_eq!(
            catalog().len(),
            BUILTIN_THEME_SOURCES.len(),
            "every built-in theme must parse and have a unique id"
        );
    }

    #[test]
    fn the_default_theme_exists_and_the_catalog_has_both_modes() {
        assert_eq!(default_theme().id, DEFAULT_THEME_ID);
        assert!(catalog().iter().any(|theme| theme.is_dark()));
        assert!(catalog().iter().any(|theme| !theme.is_dark()));
    }

    #[test]
    fn the_interface_size_is_the_body_text_size() {
        let rem_size = interface_rem_size(14.0);
        assert!((rem_size * 0.875 - 14.0).abs() < f32::EPSILON);
    }

    #[test]
    fn one_corner_radius_replaces_every_theme_radius_token() {
        for theme in catalog() {
            let chrome = theme.chrome_with_corner_radius(9);
            assert_eq!(chrome.radius, Some(9));
            assert_eq!(chrome.radius_lg, Some(9));
            assert_eq!(chrome.window_radius, Some(9));
        }
    }

    /// FILES icons follow `primary` unless a package pins a calmer accent,
    /// so a neon main colour does not glare at tree-row size.
    #[test]
    fn explorer_icons_follow_primary_unless_the_package_pins_one() {
        let theme = Theme::default();
        assert_eq!(default_theme().icon_color(&theme), theme.primary);
        let lime = get("lime").expect("lime theme");
        assert_eq!(lime.icon_color(&theme), gpui_kit::rgb(0x00ad43).into());
    }

    #[test]
    fn selected_list_rows_move_toward_the_foreground() {
        for (active, foreground, dark) in [(0x3a301a, 0xf4f1e8, true), (0xdbe6f5, 0x1d2733, false)]
        {
            let active: Hsla = gpui_kit::rgb(active).into();
            let foreground: Hsla = gpui_kit::rgb(foreground).into();
            let deeper = deepen_list_selection(active, foreground, dark);
            assert!(
                (deeper.l - foreground.l).abs() < (active.l - foreground.l).abs(),
                "selected background should gain contrast against the panel"
            );
        }
    }

    /// The shell paints these tokens directly. Leaving one unset would make
    /// the component fall back to gpui-kit's neutral palette and drift from
    /// the theme the file describes.
    #[test]
    fn every_theme_defines_the_tokens_the_shell_paints() {
        for theme in catalog() {
            let colors = &theme.chrome.colors;
            let missing = [
                ("background", colors.background.is_none()),
                ("foreground", colors.foreground.is_none()),
                ("border", colors.border.is_none()),
                ("title_bar.background", colors.title_bar.is_none()),
                ("title_bar.border", colors.title_bar_border.is_none()),
                ("status_bar.background", colors.status_bar.is_none()),
                ("status_bar.border", colors.status_bar_border.is_none()),
                ("tab_bar.background", colors.tab_bar.is_none()),
                ("tab.foreground", colors.tab_foreground.is_none()),
                ("tab.active.background", colors.tab_active.is_none()),
                (
                    "tab.active.foreground",
                    colors.tab_active_foreground.is_none(),
                ),
                ("sidebar.background", colors.sidebar.is_none()),
                ("sidebar.foreground", colors.sidebar_foreground.is_none()),
                ("sidebar.border", colors.sidebar_border.is_none()),
                ("sidebar.accent.background", colors.sidebar_accent.is_none()),
                (
                    "sidebar.accent.foreground",
                    colors.sidebar_accent_foreground.is_none(),
                ),
                ("primary.background", colors.primary.is_none()),
                ("primary.foreground", colors.primary_foreground.is_none()),
                ("secondary.background", colors.secondary.is_none()),
                (
                    "secondary.foreground",
                    colors.secondary_foreground.is_none(),
                ),
                ("accent.background", colors.accent.is_none()),
                ("accent.foreground", colors.accent_foreground.is_none()),
                ("muted.background", colors.muted.is_none()),
                ("muted.foreground", colors.muted_foreground.is_none()),
                ("popover.background", colors.popover.is_none()),
                ("popover.foreground", colors.popover_foreground.is_none()),
                ("selection.background", colors.selection.is_none()),
                ("input.border", colors.input.is_none()),
                ("ring", colors.ring.is_none()),
                ("caret", colors.caret.is_none()),
                ("list.background", colors.list.is_none()),
                ("list.hover.background", colors.list_hover.is_none()),
                ("list.active.background", colors.list_active.is_none()),
                (
                    "scrollbar.thumb.background",
                    colors.scrollbar_thumb.is_none(),
                ),
                ("danger.background", colors.danger.is_none()),
                ("danger.foreground", colors.danger_foreground.is_none()),
                ("success.background", colors.success.is_none()),
                ("warning.background", colors.warning.is_none()),
                ("info.background", colors.info.is_none()),
            ];
            for (token, absent) in missing {
                assert!(!absent, "theme {} does not set {token}", theme.id);
            }
        }
    }

    #[test]
    fn legacy_theme_names_map_onto_builtin_ids() {
        assert_eq!(normalize_id("深色"), default_for(ThemeMode::Dark).id);
        assert_eq!(normalize_id("浅色"), default_for(ThemeMode::Light).id);
        assert_eq!(normalize_id("dark"), default_for(ThemeMode::Dark).id);
        assert_eq!(normalize_id(DEFAULT_THEME_ID), DEFAULT_THEME_ID);
        assert_eq!(normalize_id("no-such-theme"), DEFAULT_THEME_ID);
    }

    #[test]
    fn terminal_colours_are_opaque_six_digit_hex() {
        assert_eq!(parse_hex("#0d1117"), Some(0x0d1117));
        assert_eq!(parse_hex("0D1117"), Some(0x0d1117));
        assert_eq!(parse_hex("#0d1117ff"), None);
        assert_eq!(parse_hex("#0d11"), None);
        assert_eq!(parse_hex("#0d11zz"), None);
    }

    /// A package that cannot be read is not a theme. Keep text and the
    /// primary button legible in every built-in.
    #[test]
    fn every_theme_keeps_text_legible() {
        for theme in catalog() {
            let colors = &theme.chrome.colors;
            let foreground = parse_hex(colors.foreground.as_ref().unwrap()).unwrap();
            let background = parse_hex(colors.background.as_ref().unwrap()).unwrap();
            let muted = parse_hex(colors.muted_foreground.as_ref().unwrap()).unwrap();
            let primary = parse_hex(colors.primary.as_ref().unwrap()).unwrap();
            let primary_text = parse_hex(colors.primary_foreground.as_ref().unwrap()).unwrap();
            assert!(
                contrast(foreground, background) >= 7.0,
                "theme {}: text contrast too low",
                theme.id
            );
            assert!(
                contrast(muted, background) >= 3.0,
                "theme {}: muted text contrast too low",
                theme.id
            );
            assert!(
                contrast(primary_text, primary) >= 3.0,
                "theme {}: primary button text contrast too low",
                theme.id
            );
        }
    }

    #[test]
    fn picker_samples_the_installed_colors_for_each_package() {
        for package in catalog() {
            let preview = package.preview_theme();
            let (background, primary) = package.swatch();
            assert_eq!(primary, preview.primary, "{}", package.id);
            assert_eq!(background, package.terminal_sample()[0]);
            assert_eq!(preview.is_dark(), package.is_dark());
            assert_eq!(preview.highlight_theme.appearance, package.mode());
        }
    }

    #[test]
    fn tide_and_sea_salt_keep_code_and_terminal_text_legible() {
        for id in ["tide", "sea-salt"] {
            let theme = get(id).unwrap();
            let terminal = &theme.terminal;
            assert!(contrast(terminal.foreground, terminal.background) >= 7.0);
            assert!(contrast(terminal.dim_foreground, terminal.background) >= 4.5);
            assert!(contrast(terminal.foreground, terminal.selection) >= 4.5);
            // PowerShell and other CLIs use ANSI white for arguments, even
            // on a light background. Preserve ANSI black as a dark fill.
            for (index, &color) in terminal.ansi.iter().enumerate().skip(1) {
                assert!(
                    contrast(color, terminal.background) >= 4.5,
                    "{id} ANSI {index} is hard to read on the terminal background"
                );
            }
            let rgb = |color: Hsla| u32::from(color.to_rgb()) >> 8;
            let ui = theme.preview_theme();
            for (text, surface) in [
                (ui.primary_foreground, ui.primary),
                (ui.primary, ui.background),
                (ui.sidebar_accent_foreground, ui.sidebar_accent),
                (ui.muted_foreground, ui.popover),
            ] {
                assert!(contrast(rgb(text), rgb(surface)) >= 4.5, "{id}");
            }
            let editor = theme.chrome.highlight.as_ref().expect("syntax palette");
            let active_line = rgb(editor.editor_active_line.unwrap());
            for token in [
                "comment", "keyword", "string", "function", "type", "number", "variable",
            ] {
                let color = rgb(editor.syntax.style(token).unwrap().color.unwrap());
                assert!(
                    contrast(color, active_line) >= 4.5,
                    "{id} {token} is hard to read on the current line"
                );
            }
        }
    }

    fn contrast(a: u32, b: u32) -> f32 {
        let (lighter, darker) = {
            let (a, b) = (luminance(a), luminance(b));
            if a > b { (a, b) } else { (b, a) }
        };
        (lighter + 0.05) / (darker + 0.05)
    }

    fn luminance(hex: u32) -> f32 {
        let channel = |value: u32| {
            let channel = value as f32 / 255.0;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel((hex >> 16) & 0xff)
            + 0.7152 * channel((hex >> 8) & 0xff)
            + 0.0722 * channel(hex & 0xff)
    }
}
