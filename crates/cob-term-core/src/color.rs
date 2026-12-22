//! Terminal colors and the default built-in palette.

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

    /// WCAG 2.x relative luminance: 0.0 for black, 1.0 for white.
    pub fn relative_luminance(self) -> f32 {
        let channel = |value: u8| {
            let value = value as f32 / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(self.r) + 0.7152 * channel(self.g) + 0.0722 * channel(self.b)
    }

    /// WCAG 2.x contrast ratio between two colours: 1.0 when identical, 21.0
    /// for black on white. Used wherever a colour painted by the terminal (the
    /// cursor) or by a program has to stay visible on a background the other
    /// one chose.
    pub fn contrast_ratio(self, other: Self) -> f32 {
        let a = self.relative_luminance();
        let b = other.relative_luminance();
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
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

    #[test]
    fn indexed_colors_cover_the_ansi_cube_and_grayscale_ramp() {
        let palette = Palette::default();
        assert_eq!(palette.indexed(1), palette.ansi[1]);
        assert_eq!(palette.indexed(16), Rgb::new(0, 0, 0));
        assert_eq!(palette.indexed(196), Rgb::new(255, 0, 0));
        assert_eq!(palette.indexed(231), Rgb::new(255, 255, 255));
        assert_eq!(palette.indexed(232), Rgb::new(8, 8, 8));
        assert_eq!(palette.indexed(255), Rgb::new(238, 238, 238));
    }
}
