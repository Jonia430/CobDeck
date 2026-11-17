//! The terminal font.
//!
//! The embedded faces are a Nerd Font build of Cascadia Mono: they cover the
//! Powerline separators, branch icons and OS symbols that shells and prompts
//! (including a system-installed Starship) commonly print. Windows does not
//! ship a Nerd Font and Cascadia Mono has no private-use glyphs, so the
//! regular/bold/italic faces are embedded here and registered with GPUI's
//! DirectWrite text system at startup. This keeps a portable executable
//! self-contained and avoids installing a font into the user's font library.

use std::borrow::Cow;

use cob_config::FontChoice;
use gpui::{App, FontFallbacks, SharedString};

use crate::theme;

/// Family name exposed by the embedded Nerd Font faces.
pub const TERMINAL_FONT_FAMILY: &str = "CaskaydiaMono Nerd Font Mono";
/// GPUI's platform-specific UI family. It is resolved by the text system and
/// is not a concrete font name in the installed-font catalog.
pub const SYSTEM_UI_FONT_FAMILY: &str = ".SystemUIFont";

const REGULAR: &[u8] = include_bytes!("../resources/fonts/CaskaydiaMonoNerdFontMono-Regular.ttf");
const BOLD: &[u8] = include_bytes!("../resources/fonts/CaskaydiaMonoNerdFontMono-Bold.ttf");
const ITALIC: &[u8] = include_bytes!("../resources/fonts/CaskaydiaMonoNerdFontMono-Italic.ttf");
const BOLD_ITALIC: &[u8] =
    include_bytes!("../resources/fonts/CaskaydiaMonoNerdFontMono-BoldItalic.ttf");

/// Register the bundled faces before any window or text layout is created.
pub fn install(cx: &App) {
    let fonts = vec![
        Cow::Borrowed(REGULAR),
        Cow::Borrowed(BOLD),
        Cow::Borrowed(ITALIC),
        Cow::Borrowed(BOLD_ITALIC),
    ];
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        log::warn!("font: unable to register {TERMINAL_FONT_FAMILY}: {error}");
        return;
    }
    let names = cx.text_system().all_font_names();
    if !names.iter().any(|name| name == TERMINAL_FONT_FAMILY) {
        log::warn!("font: {TERMINAL_FONT_FAMILY} was not found after registration");
    } else {
        log::info!("font: {TERMINAL_FONT_FAMILY} is available");
    }
}

/// Installed families plus the embedded faces, sorted for a settings picker.
///
/// GPUI includes platform fonts and every successfully registered embedded
/// face in this list. Internal family aliases beginning with `.` are omitted;
/// the platform UI font is offered explicitly as the automatic UI choice.
pub fn available_families(cx: &App) -> Vec<SharedString> {
    let mut names: Vec<SharedString> = cx
        .text_system()
        .all_font_names()
        .into_iter()
        .filter(|name| !name.is_empty() && !name.starts_with('.'))
        .map(SharedString::from)
        .collect();
    names.sort_by(|left, right| left.to_lowercase().cmp(&right.to_lowercase()));
    names.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    names
}

pub fn is_installed(cx: &App, family: &str) -> bool {
    cx.text_system()
        .all_font_names()
        .iter()
        .any(|name| name.eq_ignore_ascii_case(family))
}

/// Resolve the code font. An explicit missing system family falls back to the
/// embedded Nerd Font and reports the requested name for the Settings hint.
pub fn resolve_code_font(
    choice: &FontChoice,
    theme: &theme::ThemeSnapshot,
    cx: &App,
) -> (SharedString, Option<SharedString>) {
    let bundled = SharedString::from(TERMINAL_FONT_FAMILY);
    match choice {
        FontChoice::Auto => {
            let Some(theme_family) = theme.font_family() else {
                return (bundled, None);
            };
            if is_installed(cx, theme_family) {
                (SharedString::from(theme_family.to_string()), None)
            } else {
                log::warn!(
                    "font: theme family {theme_family:?} is not installed; falling back to {TERMINAL_FONT_FAMILY}"
                );
                (bundled, Some(SharedString::from(theme_family.to_string())))
            }
        }
        FontChoice::Bundled => (bundled, None),
        FontChoice::System(family) => {
            if is_installed(cx, family) {
                (SharedString::from(family.clone()), None)
            } else {
                log::warn!(
                    "font: code family {family:?} is not installed; falling back to {TERMINAL_FONT_FAMILY}"
                );
                (bundled, Some(SharedString::from(family.clone())))
            }
        }
    }
}

/// Resolve the chrome font. The platform UI family is always available and is
/// therefore a safe fallback for a system family removed after it was saved.
pub fn resolve_ui_font(choice: &FontChoice, cx: &App) -> (SharedString, Option<SharedString>) {
    let system = SharedString::from(SYSTEM_UI_FONT_FAMILY);
    match choice {
        FontChoice::Auto => (system, None),
        FontChoice::Bundled => (SharedString::from(TERMINAL_FONT_FAMILY), None),
        FontChoice::System(family) => {
            if is_installed(cx, family) {
                (SharedString::from(family.clone()), None)
            } else {
                log::warn!(
                    "font: UI family {family:?} is not installed; falling back to the system UI font"
                );
                (system, Some(SharedString::from(family.clone())))
            }
        }
    }
}

/// A code font with the embedded Nerd Font as its glyph fallback. A selected
/// system font can therefore keep Powerline and agent icons without forcing
/// the user to choose a Nerd Font build.
pub fn code_font(family: impl Into<SharedString>) -> gpui::Font {
    let mut font = gpui::font(family);
    font.fallbacks = Some(FontFallbacks::from_fonts(vec![
        TERMINAL_FONT_FAMILY.to_string(),
    ]));
    font
}
