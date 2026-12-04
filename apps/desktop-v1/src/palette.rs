//! Terminal colours for the 1.0 shell.
//!
//! Chrome colours come from the gpui-kit theme. gpui-kit has no ANSI palette,
//! so the 16 terminal colours live here as one table per scheme and the
//! background/foreground/cursor are taken from the active theme. This keeps the
//! terminal visually attached to the chrome without introducing a second
//! application-wide colour source.

use cob_term::{Palette, Rgb};
use gpui_kit::component::Theme;
use gpui_kit::{Hsla, Rgba};

/// Dark ANSI 0-15. Same family as the 0.x default palette so existing
/// screenshots and agent TUIs keep their colours.
const DARK_ANSI: [u32; 16] = [
    0x151a20, 0xff6b6b, 0x8bd49c, 0xe6c07b, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc8d0da, 0x4a5566,
    0xff8787, 0xa9e6b8, 0xf2d29b, 0x9ab8ff, 0xd0b5ff, 0xa4e4ff, 0xeef3f8,
];

/// Light ANSI 0-15: dark enough to read on a near-white terminal surface.
const LIGHT_ANSI: [u32; 16] = [
    0x24292f, 0xcf222e, 0x116329, 0x9a6700, 0x0969da, 0x8250df, 0x1b7c83, 0x6e7781, 0x57606a,
    0xa40e26, 0x1a7f37, 0xbf8700, 0x218bff, 0xa475f9, 0x3192aa, 0x8c959f,
];

fn to_rgb(color: Hsla) -> Rgb {
    let rgba = Rgba::from(color);
    Rgb::new(
        (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

/// The fill behind selected terminal cells. gpui-kit's `selection` token can
/// be translucent; the grid paints an opaque `u32`, so blend it over the pane
/// background first. This keeps the selection readable on both themes.
pub fn selection_fill(theme: &Theme) -> u32 {
    let selection = Rgba::from(theme.selection);
    let background = Rgba::from(theme.background);
    let alpha = selection.a.clamp(0.0, 1.0);
    let blend = |fg: f32, bg: f32| {
        ((fg * alpha + bg * (1.0 - alpha)).clamp(0.0, 1.0) * 255.0).round() as u32
    };
    (blend(selection.r, background.r) << 16)
        | (blend(selection.g, background.g) << 8)
        | blend(selection.b, background.b)
}

pub fn terminal_palette(theme: &Theme) -> Palette {
    let ansi = if theme.is_dark() {
        DARK_ANSI
    } else {
        LIGHT_ANSI
    };
    Palette {
        ansi: ansi.map(Rgb::from_hex),
        foreground: to_rgb(theme.foreground),
        background: to_rgb(theme.background),
        cursor: to_rgb(theme.primary),
        bright_foreground: to_rgb(theme.foreground),
        dim_foreground: to_rgb(theme.muted_foreground),
        dim_background: to_rgb(theme.background),
    }
}
