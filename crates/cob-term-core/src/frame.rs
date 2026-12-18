//! Immutable snapshots handed from the session thread to the UI.
//!
//! The UI never parses bytes and never owns terminal state. It paints the
//! latest `Frame`; the next frame is a complete, coherent picture. This is what
//! makes fast output and live window resizing safe: there is exactly one
//! writer to the terminal state.

use crate::color::{Palette, Rgb};
use std::collections::HashMap;
use std::time::SystemTime;

/// Per-cell SGR attributes that affect painting.
///
/// Only attributes the renderer must act on beyond colour live here. DIM,
/// INVERSE and HIDDEN are intentionally absent: the Ghostty style resolver
/// already folds them into the final `fg`/`bg` of a [`FrameCell`], so carrying
/// the flags would give the renderer a second way to apply them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// SGR 58 underline colour, already resolved against the palette. `None`
    /// means the underline (if any) uses the foreground colour.
    pub underline_color: Option<Rgb>,
    /// The underline colour is a fixed SGR colour (truecolour or a 256-colour
    /// table entry) that does not follow the active palette.
    pub(crate) underline_color_cached: bool,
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
    /// `fg` is a fixed colour baked by the application (SGR truecolour or a
    /// fixed 256-colour table entry) rather than one resolved from the active
    /// palette, so a theme switch has to remap it.
    pub(crate) fg_cached: bool,
    /// Same as `fg_cached`, for the background.
    pub(crate) bg_cached: bool,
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
            fg_cached: false,
            bg_cached: false,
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
    /// (`ghostty::keys`), which disambiguates Ctrl+I from Tab and Shift+Enter
    /// from Enter.
    pub kitty_keyboard: u8,
    /// DECSET 9001: the program asked for Win32 input mode records. When set,
    /// non-ASCII text has to be encoded as `CSI Vk;Sc;Uc;Kd;Cs;Rc _` records;
    /// ConPTY's raw UTF-8 input path drops some multi-byte characters (for
    /// example the Chinese curly quotes) once the mode is on.
    pub win32_input: bool,
}

impl Modes {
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
    /// Wall-clock output time for each visible line. While a line is active
    /// this is its latest output time; once the cursor moves below it, the
    /// value is fixed to the line's completion time. This is presentation
    /// metadata and never enters terminal cells or clipboard text. Empty when
    /// line timestamps are disabled.
    pub row_timestamps: Vec<Option<SystemTime>>,
}

impl Frame {
    /// Follow a palette change for a TUI that cached the terminal's default
    /// foreground and background at startup.
    ///
    /// Agent CLIs such as Codex and Claude Code resolve their own palette when
    /// they start and emit the result as fixed colours. Changing only
    /// [`crate::Palette`] therefore leaves their surfaces and syntax colours on
    /// the previous light/dark scheme. Re-project cached backgrounds onto the
    /// target axis and re-light foregrounds so they keep their hue and remain
    /// readable against the new background. Only colours baked into the output
    /// are touched; default and ANSI 0-15 colours were already resolved by the
    /// kernel against the target palette.
    pub fn remap_cached_terminal_palette(&mut self, source: &Palette, target: &Palette) {
        self.remap_cached_terminal_palette_rows(source, target, 0..self.rows as usize);
    }

    /// Remap only the committed scrollback rows currently in the viewport.
    ///
    /// A TUI that opted into DEC 2031 can repaint its live screen after a
    /// palette change, but it cannot rewrite lines that already scrolled into
    /// history. Leaving the live rows alone avoids remapping the program's
    /// newly rendered true colours a second time.
    pub fn remap_cached_terminal_palette_scrollback(&mut self, source: &Palette, target: &Palette) {
        let history_rows = self
            .display_offset
            .min(self.history_size)
            .min(self.rows as usize);
        self.remap_cached_terminal_palette_rows(source, target, 0..history_rows);
    }

    fn remap_cached_terminal_palette_rows(
        &mut self,
        source: &Palette,
        target: &Palette,
        rows: std::ops::Range<usize>,
    ) {
        if rows.is_empty()
            || (source.foreground == target.foreground && source.background == target.background)
        {
            return;
        }
        let cols = self.cols as usize;
        let start = rows.start.min(self.rows as usize) * cols;
        let end = rows.end.min(self.rows as usize) * cols;
        if start >= end || end > self.cells.len() {
            return;
        }
        let mut backgrounds = HashMap::new();
        let mut foregrounds = HashMap::new();
        for cell in &mut self.cells[start..end] {
            // Default and palette-indexed colours were already re-resolved by
            // the kernel against `target`; only baked colours hold the old
            // theme. Remapping the former would corrupt inverse, faint and
            // hidden cells and shift ANSI colours away from the new palette.
            let old_bg = if cell.bg_default {
                source.background
            } else {
                cell.bg
            };
            let new_bg = if cell.bg_default {
                target.background
            } else if cell.bg_cached {
                let mapped = *backgrounds.entry(cell.bg).or_insert_with(|| {
                    remap_cached_background(
                        cell.bg,
                        source.background,
                        source.foreground,
                        target.background,
                        target.foreground,
                    )
                });
                cell.bg = mapped;
                mapped
            } else {
                cell.bg
            };
            if cell.fg_cached {
                let key = (cell.fg, old_bg, new_bg);
                cell.fg = *foregrounds
                    .entry(key)
                    .or_insert_with(|| remap_cached_foreground(cell.fg, old_bg, new_bg, target));
            }
            if cell.style.underline_color_cached
                && let Some(colour) = cell.style.underline_color
            {
                let key = (colour, old_bg, new_bg);
                cell.style.underline_color =
                    Some(*foregrounds.entry(key).or_insert_with(|| {
                        remap_cached_foreground(colour, old_bg, new_bg, target)
                    }));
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
            row_timestamps: Vec::new(),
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
            && self.row_timestamps == other.row_timestamps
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

const MIN_REMAPPED_CONTRAST: f32 = 4.5;
const BACKGROUND_AXIS_MIN: f32 = -0.25;
const BACKGROUND_AXIS_MAX: f32 = 0.5;
const MAX_BACKGROUND_TINT: f32 = 64.0;

/// A cached colour projected onto the source theme's background-to-foreground
/// axis. `amount` is zero at the background and one at the foreground.
#[derive(Clone, Copy)]
struct AxisProjection {
    amount: f32,
    projected: [f32; 3],
}

fn project_onto_axis(colour: Rgb, source_bg: Rgb, source_fg: Rgb) -> Option<AxisProjection> {
    let axis = [
        source_fg.r as f32 - source_bg.r as f32,
        source_fg.g as f32 - source_bg.g as f32,
        source_fg.b as f32 - source_bg.b as f32,
    ];
    let norm = axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2];
    if norm < 1.0 {
        return None;
    }
    let relative = [
        colour.r as f32 - source_bg.r as f32,
        colour.g as f32 - source_bg.g as f32,
        colour.b as f32 - source_bg.b as f32,
    ];
    let amount = (relative[0] * axis[0] + relative[1] * axis[1] + relative[2] * axis[2]) / norm;
    Some(AxisProjection {
        amount,
        projected: [
            source_bg.r as f32 + axis[0] * amount,
            source_bg.g as f32 + axis[1] * amount,
            source_bg.b as f32 + axis[2] * amount,
        ],
    })
}

/// Move a cached surface to the same light/dark position in the target theme
/// while keeping its remaining hue. The old axis projection gives the neutral
/// brightness; the perpendicular residual is the surface tint. Capping the
/// residual lets a dark saturated fill become a light pastel (and vice versa)
/// without turning a deliberately bright badge into the new background.
fn remap_cached_background(
    colour: Rgb,
    source_bg: Rgb,
    source_fg: Rgb,
    target_bg: Rgb,
    target_fg: Rgb,
) -> Rgb {
    let Some(projection) = project_onto_axis(colour, source_bg, source_fg) else {
        return colour;
    };
    if !(BACKGROUND_AXIS_MIN..=BACKGROUND_AXIS_MAX).contains(&projection.amount) {
        return colour;
    }
    let mut residual = [
        colour.r as f32 - projection.projected[0],
        colour.g as f32 - projection.projected[1],
        colour.b as f32 - projection.projected[2],
    ];
    let residual_length =
        (residual[0] * residual[0] + residual[1] * residual[1] + residual[2] * residual[2]).sqrt();
    if residual_length > MAX_BACKGROUND_TINT {
        let scale = MAX_BACKGROUND_TINT / residual_length;
        residual = [
            residual[0] * scale,
            residual[1] * scale,
            residual[2] * scale,
        ];
    }

    let amount = projection.amount.clamp(0.0, 1.0);
    let channel = |background: u8, foreground: u8, residual: f32| {
        (background as f32 + (foreground as f32 - background as f32) * amount + residual)
            .clamp(0.0, 255.0)
            .round() as u8
    };
    Rgb::new(
        channel(target_bg.r, target_fg.r, residual[0]),
        channel(target_bg.g, target_fg.g, residual[1]),
        channel(target_bg.b, target_fg.b, residual[2]),
    )
}

/// Re-light a cached foreground against its remapped cell background while
/// preserving hue and saturation. The original contrast ratio is carried over
/// (with a readable floor) so dark text becomes light after a dark/light flip
/// and syntax colours remain distinguishable instead of disappearing.
fn remap_cached_foreground(colour: Rgb, old_bg: Rgb, new_bg: Rgb, target: &Palette) -> Rgb {
    if colour == old_bg {
        // HIDDEN is folded to fg == bg by the terminal kernel; do not expose it.
        return new_bg;
    }

    let source_contrast = contrast_ratio(colour, old_bg);
    let default_contrast = contrast_ratio(target.foreground, target.background);
    let desired_contrast = source_contrast.clamp(
        MIN_REMAPPED_CONTRAST,
        default_contrast.max(MIN_REMAPPED_CONTRAST),
    );
    let dark_text = contrast_ratio(Rgb::new(0, 0, 0), new_bg)
        >= contrast_ratio(Rgb::new(255, 255, 255), new_bg);
    let background_luminance = relative_luminance(new_bg);
    let target_luminance = if dark_text {
        (background_luminance + 0.05) / desired_contrast - 0.05
    } else {
        desired_contrast * (background_luminance + 0.05) - 0.05
    };
    recolour_with_luminance(colour, target_luminance.clamp(0.0, 1.0))
}

#[derive(Clone, Copy)]
struct Hsl {
    hue: f32,
    saturation: f32,
}

fn recolour_with_luminance(colour: Rgb, target_luminance: f32) -> Rgb {
    let hsl = rgb_to_hsl(colour);
    let mut low = 0.0;
    let mut high = 1.0;
    for _ in 0..20 {
        let mid = (low + high) * 0.5;
        if relative_luminance(hsl_to_rgb(hsl.hue, hsl.saturation, mid)) < target_luminance {
            low = mid;
        } else {
            high = mid;
        }
    }
    hsl_to_rgb(hsl.hue, hsl.saturation, (low + high) * 0.5)
}

fn rgb_to_hsl(colour: Rgb) -> Hsl {
    let r = colour.r as f32 / 255.0;
    let g = colour.g as f32 / 255.0;
    let b = colour.b as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let lightness = (max + min) * 0.5;
    let delta = max - min;
    if delta.abs() < f32::EPSILON {
        return Hsl {
            hue: 0.0,
            saturation: 0.0,
        };
    }
    let saturation = if lightness <= 0.5 {
        delta / (max + min)
    } else {
        delta / (2.0 - max - min)
    };
    let hue = if (max - r).abs() < f32::EPSILON {
        ((g - b) / delta + if g < b { 6.0 } else { 0.0 }) / 6.0
    } else if (max - g).abs() < f32::EPSILON {
        ((b - r) / delta + 2.0) / 6.0
    } else {
        ((r - g) / delta + 4.0) / 6.0
    };
    Hsl { hue, saturation }
}

fn hsl_to_rgb(hue: f32, saturation: f32, lightness: f32) -> Rgb {
    let q = if lightness < 0.5 {
        lightness * (1.0 + saturation)
    } else {
        lightness + saturation - lightness * saturation
    };
    let p = 2.0 * lightness - q;
    let channel = |t: f32| {
        let mut t = t;
        if t < 0.0 {
            t += 1.0;
        } else if t > 1.0 {
            t -= 1.0;
        }
        let value = if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        };
        (value.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    Rgb::new(
        channel(hue + 1.0 / 3.0),
        channel(hue),
        channel(hue - 1.0 / 3.0),
    )
}

fn relative_luminance(colour: Rgb) -> f32 {
    let channel = |value: u8| {
        let value = value as f32 / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(colour.r) + 0.7152 * channel(colour.g) + 0.0722 * channel(colour.b)
}

fn contrast_ratio(a: Rgb, b: Rgb) -> f32 {
    let a = relative_luminance(a);
    let b = relative_luminance(b);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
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

        after.row_timestamps = vec![None, Some(SystemTime::UNIX_EPOCH)];
        assert!(
            !before.shows_same_picture(&after),
            "timestamp metadata is visible and must invalidate the frame"
        );
        after.row_timestamps.clear();

        assert!(before.shows_same_picture(&after));
    }

    fn assert_readable(fg: Rgb, bg: Rgb) {
        let contrast = contrast_ratio(fg, bg);
        assert!(
            contrast >= 4.4,
            "{fg:?} on {bg:?} has only {contrast:.2}:1 contrast"
        );
    }

    #[test]
    fn cached_agent_chrome_and_accents_follow_a_scheme_switch() {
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
        let mut frame = Frame::empty(4, 1);

        // An agent's composer fill is a small monochrome lift from the cached
        // background. Default text has already resolved to the new foreground.
        frame.cells[0].bg = Rgb::new(31, 30, 36);
        frame.cells[0].bg_cached = true;
        frame.cells[0].bg_default = false;
        frame.cells[0].fg = target.foreground;
        // Secondary chrome is a mix toward the cached foreground.
        frame.cells[1].fg = Rgb::new(178, 174, 186);
        frame.cells[1].fg_cached = true;
        frame.cells[1].bg = target.background;
        frame.cells[1].bg_default = true;
        // A syntax accent keeps its hue while its lightness follows the theme.
        frame.cells[2].fg = Rgb::new(217, 119, 87);
        frame.cells[2].fg_cached = true;
        frame.cells[2].bg = Rgb::new(31, 30, 36);
        frame.cells[2].bg_cached = true;
        frame.cells[2].bg_default = false;
        // HIDDEN is folded into fg == bg and must not become visible.
        frame.cells[3].fg = Rgb::new(31, 30, 36);
        frame.cells[3].fg_cached = true;
        frame.cells[3].bg = Rgb::new(31, 30, 36);
        frame.cells[3].bg_cached = true;
        frame.cells[3].bg_default = false;

        frame.remap_cached_terminal_palette(&source, &target);

        assert!(
            frame.cells[0].bg.r > 220,
            "the cached dark fill stayed dark"
        );
        assert_eq!(frame.cells[0].fg, target.foreground);
        assert_readable(frame.cells[1].fg, target.background);
        assert!(frame.cells[2].bg.r > 220);
        let accent = frame.cells[2].fg;
        assert!(
            accent.r > accent.g && accent.g > accent.b,
            "the orange syntax accent lost its hue: {accent:?}"
        );
        assert_readable(accent, frame.cells[2].bg);
        assert_eq!(frame.cells[3].fg, frame.cells[3].bg);
    }

    #[test]
    fn cached_agent_syntax_and_diff_colors_follow_both_scheme_directions() {
        let dawn = Palette {
            background: Rgb::from_hex(0xf7f9fc),
            foreground: Rgb::from_hex(0x1b2330),
            ..Palette::default()
        };
        let graphite = Palette {
            background: Rgb::from_hex(0x0a0e13),
            foreground: Rgb::from_hex(0xdbe4ee),
            ..Palette::default()
        };

        // Dark agent theme: white prose, yellow strings, and the saturated
        // green/red diff strips seen in the terminal.
        let mut dark = Frame::empty(4, 1);
        dark.cells[0].fg = Rgb::new(255, 255, 255);
        dark.cells[0].fg_cached = true;
        dark.cells[1].fg = Rgb::from_hex(0xd7d787);
        dark.cells[1].fg_cached = true;
        dark.cells[2].bg = Rgb::from_hex(0x005f00);
        dark.cells[2].bg_cached = true;
        dark.cells[2].bg_default = false;
        dark.cells[2].fg = Rgb::new(255, 255, 255);
        dark.cells[2].fg_cached = true;
        dark.cells[3].bg = Rgb::from_hex(0x5f0000);
        dark.cells[3].bg_cached = true;
        dark.cells[3].bg_default = false;
        dark.cells[3].fg = Rgb::from_hex(0xff005c);
        dark.cells[3].fg_cached = true;
        dark.remap_cached_terminal_palette(&graphite, &dawn);

        assert_readable(dark.cells[0].fg, dawn.background);
        assert!(
            relative_luminance(dark.cells[0].fg) < relative_luminance(dawn.background),
            "white prose did not become dark text"
        );
        let yellow = dark.cells[1].fg;
        assert!(
            yellow.r >= yellow.b && yellow.g >= yellow.b,
            "the yellow string colour lost its hue: {yellow:?}"
        );
        assert_readable(yellow, dawn.background);
        assert!(dark.cells[2].bg.g > dark.cells[2].bg.r);
        assert!(dark.cells[2].bg.g > dark.cells[2].bg.b);
        assert_readable(dark.cells[2].fg, dark.cells[2].bg);
        assert!(dark.cells[3].bg.r > dark.cells[3].bg.g);
        assert!(dark.cells[3].bg.r > dark.cells[3].bg.b);
        assert_readable(dark.cells[3].fg, dark.cells[3].bg);

        // Light agent theme: dark prose and green/red diff fills, including
        // the line-number gutter that previously stayed pale mint.
        let mut light = Frame::empty(4, 1);
        light.cells[0].fg = dawn.foreground;
        light.cells[0].fg_cached = true;
        light.cells[1].fg = Rgb::from_hex(0x00af00);
        light.cells[1].fg_cached = true;
        light.cells[2].bg = Rgb::from_hex(0xdafbe1);
        light.cells[2].bg_cached = true;
        light.cells[2].bg_default = false;
        light.cells[2].fg = dawn.foreground;
        light.cells[2].fg_cached = true;
        light.cells[3].bg = Rgb::from_hex(0xaceebb);
        light.cells[3].bg_cached = true;
        light.cells[3].bg_default = false;
        light.cells[3].fg = dawn.foreground;
        light.cells[3].fg_cached = true;
        light.remap_cached_terminal_palette(&dawn, &graphite);

        assert_readable(light.cells[0].fg, graphite.background);
        assert_readable(light.cells[1].fg, graphite.background);
        assert!(light.cells[2].bg.g > light.cells[2].bg.r);
        assert!(light.cells[2].bg.g > light.cells[2].bg.b);
        assert!(relative_luminance(light.cells[2].bg) < 0.2);
        assert_readable(light.cells[2].fg, light.cells[2].bg);
        assert!(light.cells[3].bg.g > light.cells[3].bg.r);
        assert!(light.cells[3].bg.g > light.cells[3].bg.b);
        assert_readable(light.cells[3].fg, light.cells[3].bg);
    }

    #[test]
    fn kernel_resolved_defaults_and_palette_colours_are_left_alone() {
        let source = Palette {
            background: Rgb::from_hex(0x0a0e13),
            foreground: Rgb::from_hex(0xdbe4ee),
            ..Palette::default()
        };
        let target = Palette {
            background: Rgb::from_hex(0xf7f9fc),
            foreground: Rgb::from_hex(0x1b2330),
            ..Palette::default()
        };
        let mut frame = Frame::empty(6, 1);

        // HIDDEN with default colours resolves to the target background.
        frame.cells[0].fg = target.background;
        frame.cells[0].bg = target.background;
        // FAINT with a default foreground resolves to a target mix.
        frame.cells[1].fg = target.foreground.mix(target.background, 0.35);
        // INVERSE with default colours resolves to swapped target colours.
        frame.cells[2].fg = target.background;
        frame.cells[2].bg = target.foreground;
        frame.cells[2].bg_default = false;
        // ANSI 0-15 foreground and background follow the active palette.
        frame.cells[3].fg = target.ansi[2];
        frame.cells[4].fg = target.ansi[4];
        frame.cells[4].bg = target.ansi[1];
        frame.cells[4].bg_default = false;
        // An ANSI underline colour also follows the active palette.
        frame.cells[5].style.underline = true;
        frame.cells[5].style.underline_color = Some(target.ansi[3]);
        let before = frame.cells.clone();

        frame.remap_cached_terminal_palette(&source, &target);

        for (col, (after, original)) in frame.cells.iter().zip(&before).enumerate() {
            assert_eq!(
                (after.fg, after.bg, after.style.underline_color),
                (original.fg, original.bg, original.style.underline_color),
                "cell {col} was already resolved against the target palette"
            );
        }
    }

    #[test]
    fn cached_underline_colours_follow_the_theme() {
        let source = Palette {
            background: Rgb::from_hex(0x0a0e13),
            foreground: Rgb::from_hex(0xdbe4ee),
            ..Palette::default()
        };
        let target = Palette {
            background: Rgb::from_hex(0xf7f9fc),
            foreground: Rgb::from_hex(0x1b2330),
            ..Palette::default()
        };
        let mut frame = Frame::empty(1, 1);
        frame.cells[0].style.underline = true;
        frame.cells[0].style.underline_color = Some(Rgb::new(120, 170, 255));
        frame.cells[0].style.underline_color_cached = true;

        frame.remap_cached_terminal_palette(&source, &target);

        let underline = frame.cells[0].style.underline_color.expect("underline");
        assert_ne!(underline, Rgb::new(120, 170, 255));
        assert_readable(underline, target.background);
    }

    #[test]
    fn scrollback_only_remap_leaves_opted_in_live_rows_alone() {
        let source = Palette {
            background: Rgb::from_hex(0x0a0e13),
            foreground: Rgb::from_hex(0xdbe4ee),
            ..Palette::default()
        };
        let target = Palette {
            background: Rgb::from_hex(0xf7f9fc),
            foreground: Rgb::from_hex(0x1b2330),
            ..Palette::default()
        };
        let comment = Rgb::from_hex(0xd7d787);
        let added = Rgb::from_hex(0x005f00);
        let mut frame = Frame::empty(2, 4);
        frame.history_size = 9;
        frame.display_offset = 2;

        for row in 0..4 {
            let cell = &mut frame.cells[row * 2];
            cell.fg = comment;
            cell.fg_cached = true;
            cell.bg = target.background;
            cell.bg_default = true;
        }
        // The second visible row is also a cached green diff strip.
        frame.cells[2].bg = added;
        frame.cells[2].bg_cached = true;
        frame.cells[2].bg_default = false;

        frame.remap_cached_terminal_palette_scrollback(&source, &target);

        assert_ne!(
            frame.cells[0].fg, comment,
            "a comment in committed scrollback must follow the theme"
        );
        assert_readable(frame.cells[0].fg, target.background);
        assert_ne!(frame.cells[2].bg, added);
        assert!(
            frame.cells[2].bg.g > 200,
            "the dark green diff fill stayed dark"
        );

        // Two rows belong to the viewport's live screen. A DEC 2031 program
        // repaints those itself, so the fallback must leave them untouched.
        assert_eq!(frame.cells[4].fg, comment);
        assert_eq!(frame.cells[6].fg, comment);
    }
}
