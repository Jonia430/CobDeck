//! Immutable snapshots handed from the session thread to the UI.
//!
//! The UI never parses bytes and never owns terminal state. It paints the
//! latest `Frame`; the next frame is a complete, coherent picture. This is what
//! makes fast output and live window resizing safe: there is exactly one
//! writer to the terminal state.

use crate::color::{Palette, Rgb};
use alacritty_terminal::term::TermMode;

/// Per-cell SGR attributes that affect painting.
///
/// Only attributes the renderer must act on beyond colour live here. DIM,
/// INVERSE and HIDDEN are intentionally absent: [`Palette::cell_colors`]
/// already folds them into the final `fg`/`bg` of a [`FrameCell`], so carrying
/// the flags would give the renderer a second way to apply them.
///
/// [`Palette::cell_colors`]: crate::Palette::cell_colors
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// SGR 58 underline colour, already resolved against the palette. `None`
    /// means the underline (if any) uses the foreground colour.
    pub underline_color: Option<Rgb>,
    pub strikeout: bool,
}

/// A single grid cell prepared for rendering.
///
/// `ch` is the base character; `zero` holds the rest of the grapheme cluster
/// (combining marks, variation selectors, ZWJ sequences), so a lone character
/// carries an empty slice that never allocates. A fixed-size pair used to
/// truncate a ZWJ emoji family to three codepoints; DEC mode 2027 keeps the
/// whole cluster in one cell, so the tail has to be variable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameCell {
    pub ch: char,
    pub zero: Box<[char]>,
    pub fg: Rgb,
    pub bg: Rgb,
    /// The cell has no explicit background (SGR default), so the pane surface
    /// may show through it instead of painting `bg`. The resolved `bg` is still
    /// the theme background, for callers that paint an opaque pane.
    pub bg_default: bool,
    pub style: Style,
    /// This cell is the left half of a double-width character.
    pub wide: bool,
    /// This cell is the right half of a double-width character; it must not
    /// paint its own glyph.
    pub spacer: bool,
}

impl Default for FrameCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            zero: Box::default(),
            fg: Rgb::default(),
            bg: Rgb::default(),
            bg_default: true,
            style: Style::default(),
            wide: false,
            spacer: false,
        }
    }
}

impl FrameCell {
    /// The cell's text, including the rest of the grapheme cluster. Empty for
    /// wide spacers.
    pub fn text(&self) -> String {
        let mut text = String::with_capacity(1 + self.zero.len());
        self.push_text_into(&mut text);
        text
    }

    /// Append the cell's text to `out`. The renderer paints thousands of cells
    /// per frame, so it reuses one buffer instead of allocating per cell.
    pub fn push_text_into(&self, out: &mut String) {
        if self.spacer {
            return;
        }
        out.push(self.ch);
        for ch in self.zero.iter() {
            out.push(*ch);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Beam,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub col: u16,
    pub row: u16,
    pub shape: CursorShape,
    pub blinking: bool,
    pub visible: bool,
}

/// Which mouse events the application asked for. Collapsing these to one
/// boolean loses the drag distinction: a click-only application (DECSET 1000)
/// must not receive drag events, while 1002/1003 must.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseMode {
    #[default]
    Off,
    /// DECSET 1000: presses and releases only.
    Click,
    /// DECSET 1002: presses, releases and drags while a button is held.
    Drag,
    /// DECSET 1003: every motion event.
    Motion,
}

impl MouseMode {
    pub fn reports_motion(self) -> bool {
        matches!(self, Self::Drag | Self::Motion)
    }
}

/// The subset of terminal modes the renderer and input encoder need.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes {
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    pub mouse_mode: MouseMode,
    pub sgr_mouse: bool,
    pub alternate_screen: bool,
    pub show_cursor: bool,
    pub focus_events: bool,
    /// Kitty keyboard protocol flags, pushed by the program with
    /// `CSI > flags u`. Zero keeps `encode_key` on its byte-for-byte xterm
    /// path; a non-zero value hands key encoding to the Ghostty key encoder
    /// (`ghostty::keys`, `vt-ghostty` only), which is what disambiguates
    /// Ctrl+I from Tab and Shift+Enter from Enter. The alacritty backend never
    /// reports non-zero.
    pub kitty_keyboard: u8,
    /// DECSET 9001: the program asked for Win32 input mode records. When set,
    /// non-ASCII text has to be encoded as `CSI Vk;Sc;Uc;Kd;Cs;Rc _` records;
    /// ConPTY's raw UTF-8 input path drops some multi-byte characters (for
    /// example the Chinese curly quotes) once the mode is on.
    pub win32_input: bool,
}

impl Modes {
    pub fn from_term_mode(mode: TermMode) -> Self {
        let mouse_mode = if mode.contains(TermMode::MOUSE_MOTION) {
            MouseMode::Motion
        } else if mode.contains(TermMode::MOUSE_DRAG) {
            MouseMode::Drag
        } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
            MouseMode::Click
        } else {
            MouseMode::Off
        };
        Self {
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            mouse_mode,
            sgr_mouse: mode.contains(TermMode::SGR_MOUSE),
            alternate_screen: mode.contains(TermMode::ALT_SCREEN),
            show_cursor: mode.contains(TermMode::SHOW_CURSOR),
            focus_events: mode.contains(TermMode::FOCUS_IN_OUT),
            win32_input: mode.contains(TermMode::WIN32_INPUT),
            kitty_keyboard: 0,
        }
    }

    pub fn mouse_reporting(self) -> bool {
        self.mouse_mode != MouseMode::Off
    }
}

/// A complete visible viewport plus cursor metadata.
#[derive(Clone, Debug)]
pub struct Frame {
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<FrameCell>,
    /// One flag per visible row. `true` means this row continues on the next
    /// row because the terminal soft-wrapped it; it was not followed by an
    /// actual newline in the output.
    pub wrapped_rows: Vec<bool>,
    pub cursor: Cursor,
    pub display_offset: usize,
    pub history_size: usize,
    pub modes: Modes,
    pub generation: u64,
    /// OSC 8 hyperlinks by cell index (`row * cols + col`), sorted so the UI
    /// can look one up without scanning. Cells outside an OSC 8 span fall back
    /// to URL detection over the row text.
    pub hyperlinks: Vec<(u32, std::sync::Arc<str>)>,
}

impl Frame {
    /// Follow a palette change for a TUI that cached the terminal's default
    /// foreground and background at startup.
    ///
    /// Codex 0.175 keeps that startup palette for the lifetime of its TUI. Its
    /// monochrome chrome is emitted as truecolor mixes of the cached defaults,
    /// so changing only [`crate::Palette`] leaves the composer on the old
    /// surface while default foreground cells already take the new text
    /// colour. Map only neutral colours near the old foreground/background
    /// axis; saturated syntax accents are left untouched.
    pub fn remap_cached_terminal_palette(&mut self, source: &Palette, target: &Palette) {
        if source.foreground == target.foreground && source.background == target.background {
            return;
        }

        for cell in &mut self.cells {
            if !cell.bg_default {
                cell.bg = remap_cached_axis_color(
                    cell.bg,
                    source.background,
                    source.foreground,
                    target.background,
                    target.foreground,
                );
            }
            if !matches!(
                cell.fg,
                colour if colour == target.foreground
                    || colour == target.bright_foreground
                    || colour == target.dim_foreground
            ) {
                cell.fg = remap_cached_axis_color(
                    cell.fg,
                    source.background,
                    source.foreground,
                    target.background,
                    target.foreground,
                );
            }
            if let Some(colour) = cell.style.underline_color {
                cell.style.underline_color = Some(remap_cached_axis_color(
                    colour,
                    source.background,
                    source.foreground,
                    target.background,
                    target.foreground,
                ));
            }
        }
    }

    pub fn empty(cols: u16, rows: u16) -> Self {
        Self {
            cols,
            rows,
            cells: vec![FrameCell::default(); cols as usize * rows as usize],
            wrapped_rows: vec![false; rows as usize],
            cursor: Cursor::default(),
            display_offset: 0,
            history_size: 0,
            modes: Modes::default(),
            generation: 0,
            hyperlinks: Vec::new(),
        }
    }

    /// The OSC 8 URI covering a cell, when the program declared one.
    pub fn hyperlink(&self, row: usize, col: usize) -> Option<&str> {
        if row >= self.rows as usize || col >= self.cols as usize {
            return None;
        }
        let index = (row * self.cols as usize + col) as u32;
        self.hyperlinks
            .binary_search_by_key(&index, |(cell, _)| *cell)
            .ok()
            .map(|found| self.hyperlinks[found].1.as_ref())
    }

    /// Whether two snapshots would paint the same picture.
    ///
    /// `generation` is a cache key, not part of the picture: a feed that only
    /// sets a title, answers a device query or repaints the same cells bumps it
    /// without changing one pixel. The session actor uses this to skip
    /// publishing (and therefore skip a full-window repaint) in that case, so
    /// everything the renderer or clipboard path reads is compared and the
    /// counter is not.
    pub fn shows_same_picture(&self, other: &Self) -> bool {
        self.cols == other.cols
            && self.rows == other.rows
            && self.cells == other.cells
            && self.wrapped_rows == other.wrapped_rows
            && self.cursor == other.cursor
            && self.display_offset == other.display_offset
            && self.history_size == other.history_size
            && self.modes == other.modes
            && self.hyperlinks == other.hyperlinks
    }

    #[inline]
    pub fn cell(&self, row: usize, col: usize) -> Option<&FrameCell> {
        if row >= self.rows as usize || col >= self.cols as usize {
            return None;
        }
        self.cells.get(row * self.cols as usize + col)
    }

    /// Whether a terminal soft-wrap joins this row to the next one.
    pub fn row_wraps(&self, row: usize) -> bool {
        self.wrapped_rows.get(row).copied().unwrap_or(false)
    }

    /// Whether every cell from `col` to the end of `row` is blank.
    ///
    /// A shell line editor that previews a completion inline — PSReadLine's
    /// `InlineView` prediction (the PowerShell 7 default) or fish's
    /// autosuggestion — writes the predicted text into the grid starting at
    /// the cursor cell. The pane uses this to tell "the prompt ends here"
    /// from "the shell is already showing a suggestion", so its own reminder
    /// is never painted over text that is on screen: two renderings of the
    /// same history drift apart by a fraction of a cell at some font metrics
    /// and read as a double image.
    pub fn blank_from(&self, row: usize, col: usize) -> bool {
        let cols = self.cols as usize;
        if row >= self.rows as usize || col >= cols {
            return false;
        }
        (col..cols).all(|col| {
            self.cell(row, col)
                .is_none_or(|cell| cell.spacer || (cell.ch == ' ' && cell.zero.is_empty()))
        })
    }

    /// Plain text of one visible row. Useful for tests, search previews and
    /// accessibility.
    ///
    /// The cell buffer is validated per call instead of trusting
    /// `cols * rows`: a malformed frame (a hand-built test frame, or a future
    /// producer bug) must not slice out of bounds.
    pub fn row_text(&self, row: usize) -> String {
        if row >= self.rows as usize {
            return String::new();
        }
        let cols = self.cols as usize;
        let Some(start) = row.checked_mul(cols) else {
            return String::new();
        };
        let Some(cells) = self.cells.get(start..start + cols) else {
            return String::new();
        };
        let mut text = String::with_capacity(cols);
        for cell in cells {
            if cell.spacer {
                continue;
            }
            text.push(cell.ch);
            for ch in cell.zero.iter() {
                text.push(*ch);
            }
        }
        text
    }

    pub fn visible_text(&self) -> String {
        let mut text = String::new();
        for row in 0..self.rows as usize {
            text.push_str(self.row_text(row).trim_end());
            if row + 1 < self.rows as usize {
                text.push('\n');
            }
        }
        text
    }
}

/// Map a cached truecolor within the old theme's neutral fg/bg axis onto the
/// same position in the new theme. A generous perpendicular limit keeps soft
/// grey title/border colours, while saturated accents fall through unchanged.
fn remap_cached_axis_color(
    colour: Rgb,
    source_bg: Rgb,
    source_fg: Rgb,
    target_bg: Rgb,
    target_fg: Rgb,
) -> Rgb {
    const MAX_AXIS_DISTANCE: f32 = 48.0;

    let axis = [
        source_fg.r as f32 - source_bg.r as f32,
        source_fg.g as f32 - source_bg.g as f32,
        source_fg.b as f32 - source_bg.b as f32,
    ];
    let norm = axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2];
    if norm < 1.0 {
        return colour;
    }
    let relative = [
        colour.r as f32 - source_bg.r as f32,
        colour.g as f32 - source_bg.g as f32,
        colour.b as f32 - source_bg.b as f32,
    ];
    let amount = (relative[0] * axis[0] + relative[1] * axis[1] + relative[2] * axis[2]) / norm;
    if !(-0.05..=1.05).contains(&amount) {
        return colour;
    }
    let projected = [
        source_bg.r as f32 + axis[0] * amount,
        source_bg.g as f32 + axis[1] * amount,
        source_bg.b as f32 + axis[2] * amount,
    ];
    let distance = [
        colour.r as f32 - projected[0],
        colour.g as f32 - projected[1],
        colour.b as f32 - projected[2],
    ];
    let distance =
        (distance[0] * distance[0] + distance[1] * distance[1] + distance[2] * distance[2]).sqrt();
    if distance > MAX_AXIS_DISTANCE {
        return colour;
    }

    let amount = amount.clamp(0.0, 1.0);
    let channel = |background: u8, foreground: u8| {
        (background as f32 + (foreground as f32 - background as f32) * amount)
            .clamp(0.0, 255.0)
            .round() as u8
    };
    Rgb::new(
        channel(target_bg.r, target_fg.r),
        channel(target_bg.g, target_fg.g),
        channel(target_bg.b, target_fg.b),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_truncated_cell_buffer_reads_as_empty_instead_of_panicking() {
        let mut frame = Frame::empty(4, 2);
        frame.cells.truncate(5);
        assert_eq!(frame.row_text(0), "    ");
        // The second row starts at index 4 and needs four cells; only one is
        // left in the buffer.
        assert_eq!(frame.row_text(1), "");
        assert_eq!(frame.visible_text(), "\n");
    }

    #[test]
    fn a_shell_prediction_is_not_a_blank_tail() {
        let mut frame = Frame::empty(8, 1);
        // "PS> " ends at column 4; the rest of the row is blank.
        for (col, ch) in "PS> ".chars().enumerate() {
            frame.cells[col].ch = ch;
        }
        assert!(frame.blank_from(0, 4));
        assert!(frame.blank_from(0, 7));
        assert!(!frame.blank_from(0, 8), "past the row is not a blank tail");

        // PSReadLine paints its inline prediction from the cursor cell.
        frame.cells[4].ch = 'g';
        assert!(!frame.blank_from(0, 4));
        assert!(frame.blank_from(0, 5));

        // A combining mark on a space is visible text, and a wide spacer
        // belongs to the glyph before it.
        frame.cells[4].ch = ' ';
        frame.cells[4].zero = Box::from(['\u{0301}']);
        assert!(!frame.blank_from(0, 4));
        frame.cells[4].zero = Box::default();
        frame.cells[4].spacer = true;
        assert!(frame.blank_from(0, 4));
    }

    #[test]
    fn the_same_picture_ignores_the_generation_counter() {
        let before = Frame::empty(4, 2);
        let mut after = before.clone();
        after.generation = before.generation + 1;
        assert!(
            before.shows_same_picture(&after),
            "a feed that changed no pixel must not force a repaint"
        );

        // Every field the renderer reads still counts.
        after.cursor.col = 1;
        assert!(!before.shows_same_picture(&after));
        after.cursor.col = 0;

        after.history_size = 9;
        assert!(!before.shows_same_picture(&after));
        after.history_size = 0;

        after.modes.show_cursor = !before.modes.show_cursor;
        assert!(!before.shows_same_picture(&after));
        after.modes = before.modes;

        after
            .hyperlinks
            .push((0, std::sync::Arc::from("https://example.com")));
        assert!(!before.shows_same_picture(&after));
        after.hyperlinks.clear();

        after.cells[0].ch = 'x';
        assert!(!before.shows_same_picture(&after));
        after.cells[0].ch = before.cells[0].ch;

        after.wrapped_rows[0] = true;
        assert!(
            !before.shows_same_picture(&after),
            "copy semantics must see a wrap change even when the cells match"
        );
        after.wrapped_rows[0] = false;

        assert!(before.shows_same_picture(&after));
    }

    #[test]
    fn cached_codex_grays_follow_a_scheme_switch_without_touching_accents() {
        let source = Palette {
            background: Rgb::new(11, 10, 17),
            foreground: Rgb::new(241, 236, 247),
            ..Palette::default()
        };
        let target = Palette {
            background: Rgb::new(246, 241, 232),
            foreground: Rgb::new(56, 58, 66),
            ..Palette::default()
        };
        let mut frame = Frame::empty(3, 1);

        // Codex's composer fill is a small monochrome lift from the cached
        // background. Default text has already resolved to the new foreground.
        frame.cells[0].bg = Rgb::new(31, 30, 36);
        frame.cells[0].bg_default = false;
        frame.cells[0].fg = target.foreground;
        // Secondary chrome is a mix toward the cached foreground.
        frame.cells[1].fg = Rgb::new(178, 174, 186);
        frame.cells[1].bg = target.background;
        frame.cells[1].bg_default = true;
        // A syntax accent is not terminal-default-derived and must survive.
        frame.cells[2].fg = Rgb::new(217, 119, 87);
        frame.cells[2].bg = Rgb::new(31, 30, 36);
        frame.cells[2].bg_default = false;

        frame.remap_cached_terminal_palette(&source, &target);

        assert!(
            frame.cells[0].bg.r > 220,
            "the cached dark fill stayed dark"
        );
        assert_eq!(frame.cells[0].fg, target.foreground);
        assert!(
            frame.cells[1].fg.r < 150,
            "secondary chrome did not follow the light foreground"
        );
        assert_eq!(frame.cells[2].fg, Rgb::new(217, 119, 87));
        assert!(frame.cells[2].bg.r > 220);
    }
}
