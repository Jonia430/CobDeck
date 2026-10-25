//! The single-writer terminal state machine.
//!
//! One `Terminal` owns the VT parser and the grid. Bytes are fed from exactly
//! one thread (the session actor), and resize is applied on that same thread.
//! The UI only ever receives finished [`Frame`] snapshots, so it cannot replay
//! output, race a resize, or duplicate a line.

use std::sync::Arc;

use parking_lot::Mutex;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{CursorShape as AnsiCursorShape, Processor, Rgb as AnsiRgb};

use crate::color::{Palette, Rgb};
use crate::frame::{Cursor, CursorShape, Frame, FrameCell, Modes, Style};

/// Bytes and side effects produced by feeding data.
#[derive(Default)]
pub struct TerminalOutput {
    /// Responses the program asked for (DA, DSR, window size, colors, ...).
    pub pty_write: Vec<u8>,
    /// OSC 52 clipboard stores.
    pub clipboard: Vec<String>,
    /// BEL was received.
    pub bell: bool,
    /// New window title, if it changed.
    pub title: Option<String>,
}

#[derive(Default)]
struct Effects {
    pty_write: Vec<u8>,
    clipboard: Vec<String>,
    bell: bool,
    title: Option<String>,
    size_requests: Vec<Arc<dyn Fn(WindowSize) -> String + Send + Sync>>,
    color_requests: Vec<(usize, Arc<dyn Fn(AnsiRgb) -> String + Send + Sync>)>,
}

#[derive(Clone)]
struct Listener(Arc<Mutex<Effects>>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let mut effects = self.0.lock();
        match event {
            Event::PtyWrite(text) => effects.pty_write.extend_from_slice(text.as_bytes()),
            Event::Title(title) => effects.title = Some(title),
            Event::ResetTitle => effects.title = Some(String::new()),
            Event::ClipboardStore(_, text) => effects.clipboard.push(text),
            Event::Bell => effects.bell = true,
            Event::TextAreaSizeRequest(formatter) => effects.size_requests.push(formatter),
            Event::ColorRequest(index, formatter) => {
                effects.color_requests.push((index, formatter))
            }
            // Clipboard reads are answered by the UI; wakeups are handled by
            // the frame publisher; the rest have no terminal-grid effect.
            _ => {}
        }
    }
}

pub struct Terminal {
    term: Term<Listener>,
    parser: Processor,
    palette: Palette,
    cols: u16,
    rows: u16,
    title: String,
    bell: bool,
    generation: u64,
    effects: Arc<Mutex<Effects>>,
}

impl Terminal {
    pub fn new(cols: u16, rows: u16, scrollback: usize) -> Self {
        let cols = cols.max(2);
        let rows = rows.max(1);
        let effects = Arc::new(Mutex::new(Effects::default()));
        let listener = Listener(effects.clone());
        let config = Config {
            scrolling_history: scrollback,
            ..Config::default()
        };
        let size = GridSize::new(cols as usize, rows as usize);
        let term = Term::new(config, &size, listener);

        Self {
            term,
            parser: Processor::new(),
            palette: Palette::default(),
            cols,
            rows,
            title: String::new(),
            bell: false,
            generation: 0,
            effects,
        }
    }

    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    pub fn set_palette(&mut self, palette: Palette) {
        self.palette = palette;
        self.generation += 1;
    }

    /// Feed raw PTY/SSH bytes. Must be called from the session thread only.
    pub fn feed(&mut self, bytes: &[u8]) -> TerminalOutput {
        if bytes.is_empty() {
            return TerminalOutput::default();
        }
        self.parser.advance(&mut self.term, bytes);
        self.generation += 1;
        self.drain_effects()
    }

    fn drain_effects(&mut self) -> TerminalOutput {
        let mut effects = self.effects.lock();
        let mut output = TerminalOutput {
            pty_write: std::mem::take(&mut effects.pty_write),
            clipboard: std::mem::take(&mut effects.clipboard),
            bell: std::mem::take(&mut effects.bell),
            title: None,
        };

        if let Some(title) = effects.title.take() {
            if title != self.title {
                self.title = title.clone();
                output.title = Some(title);
            }
        }

        let window_size = WindowSize {
            num_lines: self.rows,
            num_cols: self.cols,
            cell_width: 0,
            cell_height: 0,
        };
        for formatter in effects.size_requests.drain(..) {
            output
                .pty_write
                .extend_from_slice(formatter(window_size).as_bytes());
        }
        for (index, formatter) in effects.color_requests.drain(..) {
            let color = if index < 256 {
                self.palette.indexed(index as u8)
            } else {
                self.palette.foreground
            };
            output
                .pty_write
                .extend_from_slice(formatter(to_ansi_rgb(color)).as_bytes());
        }

        self.bell |= output.bell;
        output
    }

    /// Resize the emulator grid. The caller must resize the PTY/SSH side after
    /// this returns, on the same ordered thread, so output can never be parsed
    /// against a half-updated grid.
    pub fn resize(&mut self, cols: u16, rows: u16) -> bool {
        let cols = cols.max(2);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return false;
        }
        self.term
            .resize(GridSize::new(cols as usize, rows as usize));
        self.cols = cols;
        self.rows = rows;
        self.generation += 1;
        true
    }

    pub fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }

    pub fn modes(&self) -> Modes {
        Modes::from_term_mode(*self.term.mode())
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn scroll(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        self.term.scroll_display(Scroll::Delta(delta));
        self.generation += 1;
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
        self.generation += 1;
    }

    pub fn scroll_display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    /// Build a complete frame for the UI. Cheap enough to call at 60 Hz for a
    /// normal viewport; the actor still coalesces frames during floods.
    pub fn frame(&mut self) -> Frame {
        let grid = self.term.grid();
        let cols = grid.columns();
        let rows = grid.screen_lines();
        let display_offset = grid.display_offset();
        let history_size = grid.history_size();
        let mut cells = vec![FrameCell::default(); cols * rows];

        for indexed in grid.display_iter() {
            let point = indexed.point;
            let row = point.line.0 + display_offset as i32;
            if row < 0 || row as usize >= rows || point.column.0 >= cols {
                continue;
            }
            let cell = indexed.cell;
            let flags = cell.flags;
            let (fg, bg) = self.palette.cell_colors(cell.fg, cell.bg, flags);
            let style = Style {
                bold: flags.contains(Flags::BOLD),
                italic: flags.intersects(Flags::ITALIC | Flags::BOLD_ITALIC),
                underline: flags.intersects(Flags::ALL_UNDERLINES),
                strikeout: flags.contains(Flags::STRIKEOUT),
                dim: flags.contains(Flags::DIM),
                inverse: flags.contains(Flags::INVERSE),
                hidden: flags.contains(Flags::HIDDEN),
            };
            let mut zero = ['\0'; 2];
            let mut zero_len = 0u8;
            if let Some(zero_width) = cell.zerowidth() {
                for ch in zero_width.iter().take(2) {
                    zero[zero_len as usize] = *ch;
                    zero_len += 1;
                }
            }
            cells[row as usize * cols + point.column.0] = FrameCell {
                ch: cell.c,
                zero,
                zero_len,
                fg,
                bg,
                style,
                wide: flags.contains(Flags::WIDE_CHAR),
                spacer: flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER),
            };
        }

        let cursor_point = grid.cursor.point;
        let cursor_row = cursor_point.line.0 + display_offset as i32;
        let cursor_visible = self.term.mode().contains(TermMode::SHOW_CURSOR)
            && cursor_row >= 0
            && (cursor_row as usize) < rows;
        let cursor_style = self.term.cursor_style();
        let cursor_hidden_by_shape = matches!(cursor_style.shape, AnsiCursorShape::Hidden);
        let shape = match cursor_style.shape {
            AnsiCursorShape::Block | AnsiCursorShape::HollowBlock => CursorShape::Block,
            AnsiCursorShape::Underline => CursorShape::Underline,
            AnsiCursorShape::Beam => CursorShape::Beam,
            AnsiCursorShape::Hidden => CursorShape::Block,
        };

        let frame = Frame {
            cols: cols as u16,
            rows: rows as u16,
            cells,
            cursor: Cursor {
                col: cursor_point.column.0 as u16,
                row: cursor_row.max(0) as u16,
                shape,
                blinking: cursor_style.blinking,
                visible: cursor_visible && !cursor_hidden_by_shape,
            },
            title: self.title.clone(),
            display_offset,
            history_size,
            modes: Modes::from_term_mode(*self.term.mode()),
            bell: std::mem::take(&mut self.bell),
            generation: self.generation,
        };
        frame
    }

    /// Full scrollback as plain text. Used by tests, search and diagnostics.
    pub fn dump(&self) -> String {
        let grid = self.term.grid();
        let cols = grid.columns();
        let history = grid.history_size();
        let rows = grid.screen_lines();
        let mut lines = Vec::with_capacity(history + rows);
        for line in (-(history as i32))..(rows as i32) {
            let mut text = String::with_capacity(cols);
            for col in 0..cols {
                let cell = &grid[Line(line)][Column(col)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                text.push(cell.c);
                if let Some(zero_width) = cell.zerowidth() {
                    for ch in zero_width {
                        text.push(*ch);
                    }
                }
            }
            lines.push(text.trim_end().to_string());
        }
        // Drop trailing blank rows so assertions are not dominated by padding.
        while lines.last().is_some_and(|line| line.is_empty()) {
            lines.pop();
        }
        lines.join("\n")
    }
}

fn to_ansi_rgb(color: Rgb) -> AnsiRgb {
    AnsiRgb {
        r: color.r,
        g: color.g,
        b: color.b,
    }
}

/// Local dimensions type; alacritty keeps its `TermSize` in a test module.
struct GridSize {
    columns: usize,
    screen_lines: usize,
}

impl GridSize {
    fn new(columns: usize, screen_lines: usize) -> Self {
        Self {
            columns,
            screen_lines,
        }
    }
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.screen_lines
    }

    fn screen_lines(&self) -> usize {
        self.screen_lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_output() {
        let mut term = Terminal::new(40, 10, 1000);
        term.feed(b"hello\r\nworld");
        let frame = term.frame();
        assert_eq!(frame.row_text(0).trim_end(), "hello");
        assert_eq!(frame.row_text(1).trim_end(), "world");
        assert_eq!(frame.cursor.row, 1);
        assert_eq!(frame.cursor.col, 5);
    }

    #[test]
    fn palette_recolors_existing_cells() {
        let mut term = Terminal::new(20, 4, 100);
        term.feed(b"\x1b[31mRED\x1b[0m");
        assert_eq!(
            term.frame().cell(0, 0).unwrap().fg,
            Palette::default().ansi[1],
            "red starts as the built-in palette's red"
        );

        let mut palette = Palette::default();
        palette.ansi[1] = Rgb::new(1, 2, 3);
        term.set_palette(palette);
        assert_eq!(
            term.frame().cell(0, 0).unwrap().fg,
            Rgb::new(1, 2, 3),
            "changing the palette rebuilds existing cells"
        );
    }

    #[test]
    fn terminal_reports_cursor_position() {
        let mut term = Terminal::new(20, 5, 100);
        let output = term.feed(b"\x1b[6n");
        assert!(!output.pty_write.is_empty(), "DSR must be answered");
        assert!(output.pty_write.starts_with(b"\x1b["));
    }

    #[test]
    fn reflow_keeps_content_exactly_once() {
        let mut term = Terminal::new(80, 24, 5000);
        for i in 0..300 {
            term.feed(format!("#{i:04}#\r\n").as_bytes());
        }
        // A narrow reflow, then a wide one, then a different height.
        assert!(term.resize(31, 24));
        assert!(term.resize(120, 30));
        assert!(term.resize(72, 18));

        let dump = term.dump();
        for i in 0..300 {
            let needle = format!("#{i:04}#");
            assert_eq!(
                dump.matches(&needle).count(),
                1,
                "{needle} duplicated or missing"
            );
        }
    }

    #[test]
    fn interleaved_resize_during_flood_never_duplicates() {
        let mut term = Terminal::new(90, 26, 5000);
        let widths = [47u16, 120, 33, 100, 61, 140, 72, 90];
        for (i, width) in widths.iter().enumerate() {
            for line in 0..80 {
                let id = i * 80 + line;
                term.feed(format!("#{id:04}#\r\n").as_bytes());
            }
            assert!(term.resize(*width, 26));
        }

        let dump = term.dump();
        for i in 0..(widths.len() * 80) {
            let needle = format!("#{i:04}#");
            assert_eq!(
                dump.matches(&needle).count(),
                1,
                "{needle} duplicated or missing"
            );
        }
    }
}
