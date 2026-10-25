//! The terminal font.
//!
//! Starship's official presets assume a Nerd Font for Powerline separators,
//! branch icons and OS symbols. Windows does not ship one and Cascadia Mono has
//! no private-use glyphs, so the regular/bold/italic faces are embedded here
//! and registered with GPUI's DirectWrite text system at startup. This keeps a
//! portable `hive-deck.exe` self-contained and avoids installing a font into
//! the user's font library.

use std::borrow::Cow;

use gpui::App;

/// Family name exposed by the embedded Nerd Font faces.
pub const TERMINAL_FONT_FAMILY: &str = "CaskaydiaMono Nerd Font Mono";

/// The font's SIL Open Font License, unpacked beside the Starship license.
pub const LICENSE: &str = include_str!("../resources/fonts/LICENSE");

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
