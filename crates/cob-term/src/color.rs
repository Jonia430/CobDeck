//! Terminal colors and the default built-in palette.

use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color, NamedColor};

/// A plain 24-bit color. Deliberately independent from the GUI backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: (hex >> 16) as u8,
            g: (hex >> 8) as u8,
            b: hex as u8,
        }
    }

    pub fn mix(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Self {
            r: mix(self.r, other.r),
            g: mix(self.g, other.g),
            b: mix(self.b, other.b),
        }
    }

    pub fn scale(self, factor: f32) -> Self {
        let scale = |v: u8| (v as f32 * factor).clamp(0.0, 255.0).round() as u8;
        Self {
            r: scale(self.r),
            g: scale(self.g),
            b: scale(self.b),
        }
    }
}

/// The colors a terminal can draw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// ANSI 0-15.
    pub ansi: [Rgb; 16],
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    pub bright_foreground: Rgb,
    pub dim_foreground: Rgb,
    pub dim_background: Rgb,
}

impl Default for Palette {
    fn default() -> Self {
        // The same family as the old web client, so screenshots and muscle
        // memory survive the move to the native app.
        Self {
            ansi: [
                Rgb::from_hex(0x151a20),
                Rgb::from_hex(0xff6b6b),
                Rgb::from_hex(0x8bd49c),
                Rgb::from_hex(0xe6c07b),
                Rgb::from_hex(0x7aa2f7),
                Rgb::from_hex(0xbb9af7),
                Rgb::from_hex(0x7dcfff),
                Rgb::from_hex(0xc8d0da),
                Rgb::from_hex(0x4a5566),
                Rgb::from_hex(0xff8787),
                Rgb::from_hex(0xa9e6b8),
                Rgb::from_hex(0xf2d29b),
                Rgb::from_hex(0x9ab8ff),
                Rgb::from_hex(0xd0b5ff),
                Rgb::from_hex(0xa4e4ff),
                Rgb::from_hex(0xeef3f8),
            ],
            foreground: Rgb::from_hex(0xd6dbe2),
            background: Rgb::from_hex(0x080a0d),
            cursor: Rgb::from_hex(0xc8f56a),
            bright_foreground: Rgb::from_hex(0xeef3f8),
            dim_foreground: Rgb::from_hex(0x8b95a5),
            dim_background: Rgb::from_hex(0x0e1217),
        }
    }
}

impl Palette {
    /// Resolve one cell's foreground/background, applying SGR attributes.
    pub fn cell_colors(&self, fg: Color, bg: Color, flags: Flags) -> (Rgb, Rgb) {
        let mut fg = self.resolve(fg, flags.contains(Flags::BOLD));
        let mut bg = self.resolve(bg, false);

        if flags.contains(Flags::DIM) {
            fg = fg.mix(self.background, 0.35);
        }
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if flags.contains(Flags::HIDDEN) {
            fg = bg;
        }
        (fg, bg)
    }

    /// Resolve a color, brightening ANSI 0-7 when bold is requested.
    pub fn resolve(&self, color: Color, bold: bool) -> Rgb {
        match color {
            Color::Spec(rgb) => Rgb::new(rgb.r, rgb.g, rgb.b),
            Color::Indexed(index) => {
                let index = if bold && index < 8 { index + 8 } else { index };
                self.indexed(index)
            }
            Color::Named(name) => self.named(name, bold),
        }
    }

    fn named(&self, name: NamedColor, bold: bool) -> Rgb {
        use NamedColor::*;
        match name {
            Foreground => {
                if bold {
                    self.bright_foreground
                } else {
                    self.foreground
                }
            }
            Background => self.background,
            Cursor => self.cursor,
            Black => self.ansi[if bold { 8 } else { 0 }],
            Red => self.ansi[if bold { 9 } else { 1 }],
            Green => self.ansi[if bold { 10 } else { 2 }],
            Yellow => self.ansi[if bold { 11 } else { 3 }],
            Blue => self.ansi[if bold { 12 } else { 4 }],
            Magenta => self.ansi[if bold { 13 } else { 5 }],
            Cyan => self.ansi[if bold { 14 } else { 6 }],
            White => self.ansi[if bold { 15 } else { 7 }],
            BrightBlack => self.ansi[8],
            BrightRed => self.ansi[9],
            BrightGreen => self.ansi[10],
            BrightYellow => self.ansi[11],
            BrightBlue => self.ansi[12],
            BrightMagenta => self.ansi[13],
            BrightCyan => self.ansi[14],
            BrightWhite => self.ansi[15],
            BrightForeground => self.bright_foreground,
            DimForeground => self.dim_foreground,
            DimBlack => self.ansi[0].scale(0.66),
            DimRed => self.ansi[1].scale(0.66),
            DimGreen => self.ansi[2].scale(0.66),
            DimYellow => self.ansi[3].scale(0.66),
            DimBlue => self.ansi[4].scale(0.66),
            DimMagenta => self.ansi[5].scale(0.66),
            DimCyan => self.ansi[6].scale(0.66),
            DimWhite => self.ansi[7].scale(0.66),
        }
    }

    /// Resolve an xterm 256-color index.
    pub fn indexed(&self, index: u8) -> Rgb {
        match index {
            0..=15 => self.ansi[index as usize],
            16..=231 => {
                let i = index - 16;
                let steps = [0u8, 95, 135, 175, 215, 255];
                Rgb::new(
                    steps[(i / 36) as usize],
                    steps[((i % 36) / 6) as usize],
                    steps[(i % 6) as usize],
                )
            }
            232..=255 => {
                let level = 8 + (index - 232) * 10;
                Rgb::new(level, level, level)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DIM, INVERSE and HIDDEN have exactly one representation: the resolved
    /// `fg`/`bg`. `FrameCell::style` deliberately carries none of them.
    #[test]
    fn dim_inverse_and_hidden_are_resolved_into_the_cell_colors() {
        let palette = Palette::default();
        let fg = Color::Named(NamedColor::Foreground);
        let bg = Color::Named(NamedColor::Background);
        let (plain_fg, plain_bg) = palette.cell_colors(fg, bg, Flags::empty());

        let (dim_fg, dim_bg) = palette.cell_colors(fg, bg, Flags::DIM);
        assert_ne!(dim_fg, plain_fg);
        assert_eq!(dim_fg, plain_fg.mix(palette.background, 0.35));
        assert_eq!(dim_bg, plain_bg);

        let (inverse_fg, inverse_bg) = palette.cell_colors(fg, bg, Flags::INVERSE);
        assert_eq!(inverse_fg, plain_bg);
        assert_eq!(inverse_bg, plain_fg);

        let (hidden_fg, hidden_bg) = palette.cell_colors(fg, bg, Flags::HIDDEN);
        assert_eq!(hidden_fg, hidden_bg);
        assert_ne!(hidden_fg, plain_fg);
    }
}
