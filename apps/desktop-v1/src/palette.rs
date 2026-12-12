//! Terminal colours for the 1.0 shell.
//!
//! Both halves come from the active theme package: the chrome tokens style the
//! gpui-kit components, and the package's `terminal` table supplies the ANSI
//! palette, foreground/background, cursor and selection. There is no second
//! ANSI table here, so adding a theme never means touching this file.

use cob_term_core::Palette;
use gpui_kit::App;

use crate::prefs::Prefs;
use crate::theme;

/// The palette installed into every new terminal session and pushed into open
/// ones when the theme changes.
pub fn terminal_palette(cx: &App) -> Palette {
    theme::resolve(&cx.global::<Prefs>().theme).palette()
}

/// The fill behind selected terminal cells. The grid paints an opaque colour,
/// so the package authors one instead of blending a translucent token.
pub fn selection_fill(cx: &App) -> u32 {
    theme::resolve(&cx.global::<Prefs>().theme).selection()
}
