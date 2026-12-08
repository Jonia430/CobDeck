//! The bundled terminal and code font.
//!
//! The 1.0 shell reuses the CaskaydiaMono Nerd Font faces shipped with 0.x.
//! Registering them into GPUI's text system makes a portable 1.0 build show
//! Powerline separators, branch icons and other Nerd Font private-use glyphs
//! without requiring the user to install a font.

use std::borrow::Cow;

use gpui_kit::{App, SharedString};

/// Family name exposed by the embedded Nerd Font faces.
pub const BUNDLED_FONT_FAMILY: &str = "CaskaydiaMono Nerd Font Mono";
/// GPUI's platform-specific UI family.
pub const SYSTEM_UI_FONT_FAMILY: &str = ".SystemUIFont";

const REGULAR: &[u8] =
    include_bytes!("../../desktop/resources/fonts/CaskaydiaMonoNerdFontMono-Regular.ttf");
const BOLD: &[u8] =
    include_bytes!("../../desktop/resources/fonts/CaskaydiaMonoNerdFontMono-Bold.ttf");
const ITALIC: &[u8] =
    include_bytes!("../../desktop/resources/fonts/CaskaydiaMonoNerdFontMono-Italic.ttf");
const BOLD_ITALIC: &[u8] =
    include_bytes!("../../desktop/resources/fonts/CaskaydiaMonoNerdFontMono-BoldItalic.ttf");

pub fn family() -> SharedString {
    SharedString::from(BUNDLED_FONT_FAMILY)
}

/// Resolve an interface family without ever laying out text in a missing
/// explicit family. An empty preference means the platform UI font.
pub fn ui_font_family(choice: &str, cx: &App) -> SharedString {
    let choice = choice.trim();
    if choice.is_empty() {
        return SharedString::from(SYSTEM_UI_FONT_FAMILY);
    }
    if cx
        .text_system()
        .all_font_names()
        .iter()
        .any(|name| name.eq_ignore_ascii_case(choice))
    {
        SharedString::from(choice)
    } else {
        log::warn!(
            "font: interface family {choice:?} is not installed; falling back to {SYSTEM_UI_FONT_FAMILY}"
        );
        SharedString::from(SYSTEM_UI_FONT_FAMILY)
    }
}

/// Register the bundled faces before gpui-kit initializes its theme or opens
/// a window. Font registration is process-wide and idempotent for our use.
pub fn install(cx: &App) {
    let names = cx.text_system().all_font_names();
    if names.iter().any(|name| name == BUNDLED_FONT_FAMILY) {
        return;
    }

    let fonts = vec![
        Cow::Borrowed(REGULAR),
        Cow::Borrowed(BOLD),
        Cow::Borrowed(ITALIC),
        Cow::Borrowed(BOLD_ITALIC),
    ];
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        log::warn!("font: unable to register {BUNDLED_FONT_FAMILY}: {error}");
        return;
    }

    let names = cx.text_system().all_font_names();
    if names.iter().any(|name| name == BUNDLED_FONT_FAMILY) {
        log::info!("font: {BUNDLED_FONT_FAMILY} is available");
    } else {
        log::warn!("font: {BUNDLED_FONT_FAMILY} was not found after registration");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_embedded_face_is_a_font_file() {
        for (name, face) in [
            ("regular", REGULAR),
            ("bold", BOLD),
            ("italic", ITALIC),
            ("bold italic", BOLD_ITALIC),
        ] {
            assert!(
                matches!(&face[..4], b"\0\x01\0\0" | b"OTTO" | b"true"),
                "{name} is not an OpenType/TrueType face"
            );
        }
    }
}
