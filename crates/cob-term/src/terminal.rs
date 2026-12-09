//! The single-writer terminal state machine.
//!
//! One `Terminal` owns the VT parser and the grid. Bytes are fed from exactly
//! one thread (the session actor), and resize is applied on that same thread.
//! The UI only ever receives finished [`Frame`] snapshots, so it cannot replay
//! output, race a resize, or duplicate a line.

use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{
    Color, CursorShape as AnsiCursorShape, NamedColor, Processor, Rgb as AnsiRgb,
};

use crate::color::{Palette, Rgb};
use crate::frame::{Cursor, CursorShape, Frame, FrameCell, Modes, Style};

/// One case-insensitive occurrence found by [`Terminal::search`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    /// Grid line: negative values are scrollback history, `0..` the screen.
    pub line: i32,
    /// First column of the match.
    pub start_col: usize,
    /// Last line of the match. The alacritty grid searches one row at a time,
    /// so this always equals `line`; the field exists for the Ghostty backend,
    /// which matches across soft-wrapped row boundaries.
    pub end_line: i32,
    /// Last column of the match (inclusive).
    pub end_col: usize,
}

/// Bytes and side effects produced by feeding data.
#[derive(Default)]
pub struct TerminalOutput {
    /// Responses the program asked for (DA, DSR, window size, colors, ...).
    pub pty_write: Vec<u8>,
    /// OSC 52 clipboard stores.
    pub clipboard: Vec<String>,
    /// BEL was received.
    pub bell: bool,
}

#[derive(Default)]
struct Effects {
    pty_write: Vec<u8>,
    clipboard: Vec<String>,
    bell: bool,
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
            // The session title has one authority: `cob-agent::StatusTracker`
            // parses OSC 0/2 from the same byte stream. Keeping another copy in
            // the emulator is what let the sidebar and the terminal disagree.
            Event::Title(_) | Event::ResetTitle => {}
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

/// ANSI 0 by either spelling: `SGR 40` names black, `SGR 48;5;0` indexes it.
fn is_ansi_black(color: Color) -> bool {
    matches!(color, Color::Named(NamedColor::Black) | Color::Indexed(0))
}

pub struct Terminal {
    term: Term<Listener>,
    parser: Processor,
    palette: Palette,
    /// Paint an explicit ANSI black background as the default background. See
    /// [`TerminalOptions::black_background_is_default`](crate::TerminalOptions).
    black_background_is_default: bool,
    cols: u16,
    rows: u16,
    /// Painted cell size in device-independent pixels, reported by the UI.
    /// Programs query it with CSI 14 t/16 t; replying 0×0 breaks TUI layout.
    cell_width: u16,
    cell_height: u16,
    generation: u64,
    effects: Arc<Mutex<Effects>>,
    /// Last PTY/SSH output. A program repaint after a transport resize must
    /// settle before the wrapped top line is restored.
    last_output: Instant,
    /// Set after the PTY has been told its new size. Programs such as
    /// PowerShell repaint in response, which can undo the grid-level fix.
    post_resize_repaint: Option<PostResizeRepaint>,
}

struct PostResizeRepaint {
    started: Instant,
    saw_output: bool,
}

impl Terminal {
    /// Backend-parity constructor. The alacritty backend has no pull option, so
    /// `resize_pull_scrollback` is ignored here; `black_background_is_default`
    /// is honoured by both backends.
    pub fn new_with_options(
        cols: u16,
        rows: u16,
        scrollback: usize,
        options: crate::TerminalOptions,
    ) -> Self {
        let mut terminal = Self::new(cols, rows, scrollback);
        terminal.black_background_is_default = options.black_background_is_default;
        terminal
    }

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
            black_background_is_default: false,
            cols,
            rows,
            // Unknown until the UI paints the pane; a real value replaces
            // this on the first measured frame.
            cell_width: 0,
            cell_height: 0,
            generation: 0,
            effects,
            last_output: Instant::now(),
            post_resize_repaint: None,
        }
    }

    /// Record the painted cell size so CSI 14/16 replies carry real pixels.
    pub fn set_cell_size(&mut self, width: u16, height: u16) {
        self.cell_width = width;
        self.cell_height = height;
    }

    pub fn cell_size(&self) -> (u16, u16) {
        (self.cell_width, self.cell_height)
    }

    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    pub fn set_palette(&mut self, palette: Palette) {
        self.palette = palette;
        self.generation += 1;
    }

    /// The alacritty migration backend does not implement the color-scheme
    /// report extension used by the Ghostty product backend.
    pub fn color_scheme_report(&self) -> Option<Vec<u8>> {
        None
    }

    /// Feed raw PTY/SSH bytes. Must be called from the session thread only.
    pub fn feed(&mut self, bytes: &[u8]) -> TerminalOutput {
        if bytes.is_empty() {
            return TerminalOutput::default();
        }
        self.parser.advance(&mut self.term, bytes);
        self.note_output();
        self.generation += 1;
        self.drain_effects()
    }

    fn note_output(&mut self) {
        self.last_output = Instant::now();
        if let Some(repaint) = self.post_resize_repaint.as_mut() {
            repaint.saw_output = true;
        }
    }

    fn drain_effects(&mut self) -> TerminalOutput {
        let mut effects = self.effects.lock();
        let mut output = TerminalOutput {
            pty_write: std::mem::take(&mut effects.pty_write),
            clipboard: std::mem::take(&mut effects.clipboard),
            bell: std::mem::take(&mut effects.bell),
        };

        let window_size = WindowSize {
            num_lines: self.rows,
            num_cols: self.cols,
            cell_width: self.cell_width,
            cell_height: self.cell_height,
        };
        for formatter in effects.size_requests.drain(..) {
            output
                .pty_write
                .extend_from_slice(formatter(window_size).as_bytes());
        }
        for (index, formatter) in effects.color_requests.drain(..) {
            // xterm reserves 256/257/258 for the foreground, background and
            // cursor colours; every earlier index is a 256-colour palette slot.
            let color = match index {
                256 => self.palette.foreground,
                257 => self.palette.background,
                258 => self.palette.cursor,
                index => self.palette.indexed(index as u8),
            };
            output
                .pty_write
                .extend_from_slice(formatter(to_ansi_rgb(color)).as_bytes());
        }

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

    /// Arm the one-shot visibility repair after the PTY/SSH resize succeeds.
    /// Its repaint arrives asynchronously through [`Self::feed`].
    pub fn note_pty_resize(&mut self) {
        self.post_resize_repaint = Some(PostResizeRepaint {
            started: Instant::now(),
            saw_output: false,
        });
    }

    /// Once the resize-triggered repaint is quiet, keep the current logical
    /// top line in the live viewport. Returns whether the grid changed.
    pub fn settle_post_resize_repaint(&mut self) -> bool {
        self.settle_post_resize_repaint_at(Instant::now())
    }

    /// Clock-injected form for tests.
    fn settle_post_resize_repaint_at(&mut self, now: Instant) -> bool {
        const MIN_WAIT: Duration = Duration::from_millis(150);
        const QUIET: Duration = Duration::from_millis(60);
        const DEADLINE: Duration = Duration::from_secs(2);

        let Some(repaint) = self.post_resize_repaint.as_ref() else {
            return false;
        };
        if now.saturating_duration_since(repaint.started) >= DEADLINE {
            self.post_resize_repaint = None;
            return false;
        }
        if !repaint.saw_output
            || now.saturating_duration_since(repaint.started) < MIN_WAIT
            || now.saturating_duration_since(self.last_output) < QUIET
        {
            return false;
        }

        self.post_resize_repaint = None;
        if self.term.grid_mut().reveal_wrapped_top_line() {
            self.generation += 1;
            true
        } else {
            false
        }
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

    /// True while the application is inside a DEC 2026 synchronized update.
    ///
    /// `vte` buffers every byte after `CSI ? 2026 h` and only applies the
    /// whole block at `CSI ? 2026 l`, so the grid never shows a half-redraw.
    pub fn synchronized(&self) -> bool {
        self.parser.sync_timeout().sync_timeout().is_some()
    }

    /// Abort a synchronized update whose deadline has passed.
    ///
    /// `vte` tracks the 150 ms deadline but leaves enforcing it to the host
    /// (alacritty's event loop calls `stop_sync`). Without this poll, a
    /// program that enables the mode and stalls would have all later output
    /// trapped in the sync buffer forever. Returns any side effects produced
    /// by the flushed bytes.
    pub fn flush_sync_if_expired(&mut self) -> Option<TerminalOutput> {
        self.flush_sync_if_expired_at(Instant::now())
    }

    fn flush_sync_if_expired_at(&mut self, now: Instant) -> Option<TerminalOutput> {
        let deadline = self.parser.sync_timeout().sync_timeout()?;
        if now < deadline {
            return None;
        }
        Some(self.stop_sync())
    }

    /// Flush a synchronized update immediately, e.g. when the session ends.
    /// Returns `None` when no update is in flight.
    pub fn flush_sync(&mut self) -> Option<TerminalOutput> {
        self.synchronized().then(|| self.stop_sync())
    }

    fn stop_sync(&mut self) -> TerminalOutput {
        self.parser.stop_sync(&mut self.term);
        self.note_output();
        self.generation += 1;
        self.drain_effects()
    }

    /// Bumped by every mutation that can change what the screen shows (output,
    /// resize, scroll, palette). Cheap "did anything change" check for callers
    /// that would otherwise rebuild the visible text on a timer.
    pub fn generation(&self) -> u64 {
        self.generation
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

    /// Scroll so `offset` lines of history sit above the viewport: `0` is the
    /// live screen, `history_size` puts the oldest line at the top. Used by
    /// the scrollbar thumb, which targets an absolute position.
    pub fn scroll_to(&mut self, offset: usize) {
        let (current, history) = {
            let grid = self.term.grid();
            (grid.display_offset(), grid.history_size())
        };
        let target = offset.min(history);
        if target != current {
            self.term
                .scroll_display(Scroll::Delta(target as i32 - current as i32));
            self.generation += 1;
        }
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
        let mut wrapped_rows = vec![false; rows];
        let mut hyperlinks: Vec<(u32, std::sync::Arc<str>)> = Vec::new();

        for indexed in grid.display_iter() {
            let point = indexed.point;
            let row = point.line.0 + display_offset as i32;
            if row < 0 || row as usize >= rows || point.column.0 >= cols {
                continue;
            }
            let cell = indexed.cell;
            let flags = cell.flags;
            if flags.contains(Flags::WRAPLINE) {
                wrapped_rows[row as usize] = true;
            }
            let (fg, bg) = self.palette.cell_colors(cell.fg, cell.bg, flags);
            // Only a cell that never received an SGR background may show the
            // pane surface. INVERSE swaps the two colours, so its resolved
            // background is a real foreground colour, not the pane base. An
            // explicit black counts as "no background" when the host renders
            // the console's legacy default that way (see
            // `TerminalOptions::black_background_is_default`).
            let bg_default = !flags.contains(Flags::INVERSE)
                && (matches!(cell.bg, Color::Named(NamedColor::Background))
                    || (self.black_background_is_default && is_ansi_black(cell.bg)));
            let style = Style {
                bold: flags.contains(Flags::BOLD),
                italic: flags.intersects(Flags::ITALIC | Flags::BOLD_ITALIC),
                underline: flags.intersects(Flags::ALL_UNDERLINES),
                underline_color: cell
                    .underline_color()
                    .map(|color| self.palette.resolve(color, false)),
                strikeout: flags.contains(Flags::STRIKEOUT),
            };
            let zero: Box<[char]> = cell
                .zerowidth()
                .map(|zero_width| zero_width.iter().copied().collect())
                .unwrap_or_default();
            let index = row as usize * cols + point.column.0;
            if let Some(link) = cell.hyperlink() {
                hyperlinks.push((index as u32, std::sync::Arc::from(link.uri())));
            }
            cells[index] = FrameCell {
                ch: cell.c,
                zero,
                fg,
                bg,
                bg_default,
                style,
                wide: flags.contains(Flags::WIDE_CHAR),
                spacer: flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER),
            };
        }

        let cursor_point = grid.cursor.point;
        // A CUP can land the cursor on the spacer cell of a wide character;
        // paint it on the glyph itself, like alacritty's RenderableCursor.
        let mut cursor_column = cursor_point.column.0;
        if cursor_column > 0
            && grid[cursor_point]
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            cursor_column -= 1;
        }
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
            wrapped_rows,
            cursor: Cursor {
                col: cursor_column as u16,
                row: cursor_row.max(0) as u16,
                shape,
                blinking: cursor_style.blinking,
                visible: cursor_visible && !cursor_hidden_by_shape,
            },
            display_offset,
            history_size,
            modes: Modes::from_term_mode(*self.term.mode()),
            generation: self.generation,
            hyperlinks,
        };
        frame
    }

    /// The live screen as text, top row first.
    ///
    /// Unlike [`dump`](Self::dump), this ignores scrollback and the scrollback
    /// viewing offset: agent-status detection must read what is visible at the
    /// bottom of the pane, not what the user scrolled back to.
    pub fn visible_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        self.visible_lines_into(&mut lines);
        lines
    }

    /// [`Self::visible_lines`] into a reusable buffer.
    ///
    /// The agent detector reads the viewport every few ticks; reusing the row
    /// `String`s keeps that poll from allocating one string per row each time.
    pub fn visible_lines_into(&self, lines: &mut Vec<String>) {
        let grid = self.term.grid();
        let cols = grid.columns();
        let rows = grid.screen_lines();
        lines.truncate(rows);
        while lines.len() < rows {
            lines.push(String::with_capacity(cols));
        }
        for (row, text) in lines.iter_mut().enumerate() {
            text.clear();
            for col in 0..cols {
                let cell = &grid[Line(row as i32)][Column(col)];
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
            let trimmed = text.trim_end().len();
            text.truncate(trimmed);
        }
    }

    /// Case-insensitive search across scrollback and the live screen.
    ///
    /// Matching is per line: a query never spans a line break. Columns are
    /// grid columns; a wide character occupies its leading column only, which
    /// is exactly how a selection is painted. Results come back oldest first
    /// and stop at `limit`, so a pathological query cannot allocate an
    /// unbounded result set on the session thread.
    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchMatch> {
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let needle: String = query.chars().flat_map(char::to_lowercase).collect();
        if needle.is_empty() {
            return Vec::new();
        }
        let grid = self.term.grid();
        let history = grid.history_size() as i32;
        let rows = grid.screen_lines() as i32;
        let mut matches = Vec::new();
        for line in -history..rows {
            if matches.len() >= limit {
                break;
            }
            let (text, columns) = self.searchable_line(Line(line));
            let mut offset = 0;
            while offset + needle.len() <= text.len() {
                let Some(found) = text[offset..].find(&needle) else {
                    break;
                };
                let start = offset + found;
                let end = start + needle.len();
                let start_char = text[..start].chars().count();
                let end_char = text[..end].chars().count();
                let (Some(&start_col), Some(&end_col)) = (
                    columns.get(start_char),
                    columns.get(end_char.saturating_sub(1)),
                ) else {
                    break;
                };
                matches.push(SearchMatch {
                    line,
                    start_col,
                    end_line: line,
                    end_col,
                });
                if matches.len() >= limit {
                    break;
                }
                offset = end;
            }
        }
        matches
    }

    /// Case-folded text of one grid line plus the column of every lowercased
    /// character. Spacer cells (the right half of a wide character) are
    /// skipped, and zero-width characters stay attached to their cell column.
    fn searchable_line(&self, line: Line) -> (String, Vec<usize>) {
        let grid = self.term.grid();
        let cols = grid.columns();
        let mut text = String::new();
        let mut columns = Vec::new();
        for col in 0..cols {
            let cell = &grid[line][Column(col)];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let mut push = |ch: char| {
                for lower in ch.to_lowercase() {
                    text.push(lower);
                    columns.push(col);
                }
            };
            push(cell.c);
            if let Some(zero_width) = cell.zerowidth() {
                for ch in zero_width {
                    push(*ch);
                }
            }
        }
        (text, columns)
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
    use std::time::{Duration, Instant};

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
    fn frame_marks_only_soft_wrapped_rows() {
        let mut term = Terminal::new(10, 4, 100);
        term.feed(b"abcdefghijklmno\r\nnext");
        let frame = term.frame();
        assert!(
            frame.row_wraps(0),
            "the first ten columns continue on row 1"
        );
        assert!(
            !frame.row_wraps(1),
            "the explicit CRLF is a hard line break"
        );
        assert!(!frame.row_wraps(2));
    }

    /// A DIM/INVERSE/HIDDEN cell is painted from its resolved colours; the
    /// frame carries no attribute flags that could apply them a second time.
    #[test]
    fn dim_inverse_and_hidden_paint_from_resolved_colors() {
        let mut term = Terminal::new(10, 2, 10);
        term.feed(b"\x1b[2;7mX\x1b[0m ");

        let frame = term.frame();
        let inverse = frame.cell(0, 0).expect("cell").clone();
        assert_eq!(inverse.ch, 'X');
        assert_ne!(inverse.fg, inverse.bg, "inverse must swap fg and bg");

        term.feed(b"\x1b[8mY");
        let frame = term.frame();
        let hidden = frame.cell(0, 2).expect("cell").clone();
        assert_eq!(hidden.ch, 'Y');
        assert_eq!(hidden.fg, hidden.bg, "a hidden cell paints its background");
    }

    #[test]
    fn a_cursor_on_a_wide_character_spacer_uses_the_glyph_column() {
        let mut term = Terminal::new(10, 3, 10);
        term.feed("中".as_bytes());
        // CUP can land on the spacer half of a double-width glyph.
        term.feed(b"\x1b[1;2H");
        let frame = term.frame();
        assert!(frame.cells[0].wide, "{:?}", frame.cells[0]);
        assert_eq!(frame.cursor.col, 0);
    }

    #[test]
    fn scrolling_moves_the_viewport_through_history() {
        let mut term = Terminal::new(20, 3, 100);
        for line in 0..10 {
            term.feed(format!("line {line}\r\n").as_bytes());
        }
        assert_eq!(term.scroll_display_offset(), 0);

        // A positive delta scrolls up into the scrollback; the visible rows
        // must follow, not just the offset.
        term.scroll(2);
        let frame = term.frame();
        assert_eq!(frame.display_offset, 2);
        // The live view is "line 8", "line 9" and the empty prompt row.
        assert_eq!(frame.row_text(0).trim_end(), "line 6");
        assert_eq!(frame.row_text(2).trim_end(), "line 8");

        // A negative delta goes back towards the live edge.
        term.scroll(-1);
        assert_eq!(term.scroll_display_offset(), 1);
        term.scroll_to_bottom();
        assert_eq!(term.scroll_display_offset(), 0);
    }

    #[test]
    fn search_reaches_scrollback_and_reports_columns() {
        let mut term = Terminal::new(20, 3, 100);
        term.feed(b"alpha needle\r\n");
        for _ in 0..6 {
            term.feed(b"filler\r\n");
        }
        term.feed(b"beta NEEDLE\r\n");
        let matches = term.search("needle", 10);
        assert_eq!(matches.len(), 2);
        // The first hit has already scrolled into history.
        assert!(matches[0].line < 0, "{matches:?}");
        assert_eq!(matches[0].start_col, 6);
        assert_eq!(matches[0].end_col, 11);
        // Matching is case-insensitive.
        assert_eq!(matches[1].start_col, 5);
        assert_eq!(matches[1].end_col, 10);
    }

    #[test]
    fn search_columns_skip_wide_character_spacers() {
        let mut term = Terminal::new(10, 2, 10);
        term.feed("中文needle".as_bytes());
        let matches = term.search("needle", 10);
        assert_eq!(matches.len(), 1);
        // Two double-width glyphs occupy columns 0..4.
        assert_eq!(matches[0].start_col, 4);
        assert_eq!(matches[0].end_col, 9);
    }

    #[test]
    fn search_caps_results_and_ignores_an_empty_query() {
        let mut term = Terminal::new(20, 4, 100);
        for _ in 0..20 {
            term.feed(b"hit\r\n");
        }
        assert_eq!(term.search("hit", 5).len(), 5);
        assert!(term.search("", 5).is_empty());
        assert!(term.search("hit", 0).is_empty());
    }

    #[test]
    fn scroll_to_targets_an_absolute_offset_and_clamps() {
        let mut term = Terminal::new(20, 3, 100);
        for line in 0..10 {
            term.feed(format!("line {line}\r\n").as_bytes());
        }
        let history = term.frame().history_size;
        assert!(history > 3);

        term.scroll_to(history / 2);
        assert_eq!(term.scroll_display_offset(), history / 2);

        term.scroll_to(history + 100);
        assert_eq!(term.scroll_display_offset(), history);

        term.scroll_to(0);
        assert_eq!(term.scroll_display_offset(), 0);
    }

    #[test]
    fn win32_input_mode_is_tracked() {
        let mut term = Terminal::new(20, 5, 100);
        assert!(!term.frame().modes.win32_input, "off by default");
        term.feed(b"\x1b[?9001h");
        assert!(
            term.frame().modes.win32_input,
            "DECSET 9001 asks for Win32 input records"
        );
        term.feed(b"\x1b[?9001l");
        assert!(!term.frame().modes.win32_input);
    }

    #[test]
    fn terminal_reports_cursor_position() {
        let mut term = Terminal::new(20, 5, 100);
        let output = term.feed(b"\x1b[6n");
        assert!(!output.pty_write.is_empty(), "DSR must be answered");
        assert!(output.pty_write.starts_with(b"\x1b["));
    }

    #[test]
    fn osc_titles_leave_the_grid_and_the_title_to_the_session_tracker() {
        let mut term = Terminal::new(30, 3, 100);
        let output = term.feed(b"\x1b]0;zero title\x07\x1b]2;window title\x07ok");
        assert!(output.pty_write.is_empty(), "a title set is not a query");
        assert!(output.clipboard.is_empty());
        let frame = term.frame();
        // The title has one authority (`cob-agent::StatusTracker`); the
        // emulator keeps no copy and must not paint the escape sequence.
        assert!(frame.visible_text().contains("ok"));
        assert!(!frame.visible_text().contains("title"));
    }

    #[test]
    fn osc52_stores_reach_the_clipboard_and_never_the_grid() {
        let mut term = Terminal::new(20, 3, 100);
        let output = term.feed(b"\x1b]52;c;aGVsbG8=\x07");
        assert_eq!(output.clipboard, vec!["hello".to_string()]);
        assert!(output.pty_write.is_empty(), "a store must not be answered");
        assert!(!term.frame().visible_text().contains("hello"));

        // `p`/`s` select the selection clipboard; both arrive as stores too.
        let output = term.feed(b"\x1b]52;p;c2VsZWN0ZWQ=\x07");
        assert_eq!(output.clipboard, vec!["selected".to_string()]);
        assert!(!term.frame().visible_text().contains("selected"));

        // An unknown target is dropped instead of guessed.
        let output = term.feed(b"\x1b]52;x;c2tpcA==\x07");
        assert!(output.clipboard.is_empty());
    }

    #[test]
    fn synchronized_output_is_applied_only_when_the_block_completes() {
        let mut term = Terminal::new(20, 3, 100);
        assert!(!term.synchronized());

        // vte buffers the update; the grid must keep the previous screen
        // until the application sends the matching release.
        term.feed(b"\x1b[?2026hhello");
        assert!(term.synchronized());
        assert_eq!(term.frame().row_text(0).trim_end(), "");

        // Split delivery must not lose the state.
        term.feed(b"\x1b[?202");
        assert!(term.synchronized());
        term.feed(b"6l");
        assert!(!term.synchronized());
        assert_eq!(term.frame().row_text(0).trim_end(), "hello");

        let dump = term.dump();
        assert!(
            !dump.contains("2026"),
            "mode bytes reached the grid: {dump:?}"
        );
    }

    #[test]
    fn expired_synchronized_update_is_flushed() {
        let mut term = Terminal::new(20, 3, 100);
        term.feed(b"\x1b[?2026hstalled");

        // vte records the deadline; the host must enforce it.
        let deadline = term
            .parser
            .sync_timeout()
            .sync_timeout()
            .expect("a synchronized update sets a deadline");
        assert!(
            term.flush_sync_if_expired_at(deadline - Duration::from_millis(1))
                .is_none()
        );
        assert_eq!(term.frame().row_text(0).trim_end(), "");

        assert!(term.flush_sync_if_expired_at(deadline).is_some());
        assert!(!term.synchronized());
        assert_eq!(term.frame().row_text(0).trim_end(), "stalled");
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

    #[test]
    fn visible_lines_reads_the_live_screen_without_scrollback() {
        let mut term = Terminal::new(10, 4, 100);
        for i in 0..8 {
            term.feed(format!("L{i}\r\n").as_bytes());
        }
        assert_eq!(term.visible_lines(), ["L5", "L6", "L7", ""]);

        // Scrolling the view back must not change what the detector reads.
        term.scroll(100);
        assert_eq!(term.visible_lines(), ["L5", "L6", "L7", ""]);
    }

    /// The actor's screen poll reuses its buffer; a second read must overwrite
    /// the rows in place instead of appending or reallocating them.
    #[test]
    fn visible_lines_into_reuses_the_row_buffers() {
        let mut term = Terminal::new(20, 3, 100);
        term.feed(b"one\r\ntwo\r\nthree");
        let mut lines = Vec::new();
        term.visible_lines_into(&mut lines);
        assert_eq!(lines, ["one", "two", "three"]);
        let pointers: Vec<*const u8> = lines.iter().map(|line| line.as_ptr()).collect();
        let capacities: Vec<usize> = lines.iter().map(String::capacity).collect();

        term.feed(b"\r\x1b[2Kshort");
        term.visible_lines_into(&mut lines);
        assert_eq!(lines, ["one", "two", "short"]);
        assert_eq!(
            lines.iter().map(|line| line.as_ptr()).collect::<Vec<_>>(),
            pointers,
            "the row Strings must be reused, not reallocated"
        );
        assert_eq!(
            lines.iter().map(String::capacity).collect::<Vec<_>>(),
            capacities
        );
    }

    #[test]
    fn soft_wrapped_content_survives_continuous_column_changes() {
        let mut term = Terminal::new(40, 8, 4000);
        let mut expected = String::new();
        for line in 0..16u8 {
            let ch = (b'A' + line) as char;
            let text: String = std::iter::repeat(ch).take(70).collect();
            expected.push_str(&text);
            term.feed(text.as_bytes());
            term.feed(b"\r\n");
        }

        // Drag-style width changes; every logical line is longer than any
        // tested width, so each resize re-wraps (and may re-join) it.
        for cols in [31u16, 12, 57, 8, 40, 23, 90, 17, 80] {
            assert!(term.resize(cols, 8), "resize to {cols}");
            let flattened: String = term.dump().chars().filter(|ch| *ch != '\n').collect();
            assert_eq!(
                flattened, expected,
                "soft-wrapped content changed at width {cols}"
            );
        }
    }

    #[test]
    fn shrinking_keeps_the_current_prompt_start_visible() {
        let mut term = Terminal::new(40, 8, 4000);
        term.feed(b"PS D:\\workspace\\cob-deck> ");

        for cols in [20, 12, 9, 12, 20] {
            assert!(term.resize(cols, 8));
            let frame = term.frame();
            let visible = frame.visible_text();
            let first_content = visible.lines().find(|line| !line.trim().is_empty());
            assert!(
                first_content.is_some_and(|line| line.starts_with("PS D:")),
                "the current prompt start moved out of the live viewport at {cols} columns:\n{visible}"
            );
            let first_row = visible
                .lines()
                .position(|line| !line.trim().is_empty())
                .expect("a non-empty prompt row");
            assert_eq!(
                (frame.cursor.row as usize, frame.cursor.col as usize),
                (first_row + 26 / cols as usize, 26 % cols as usize),
                "the cursor did not follow the prompt at {cols} columns:\n{visible}"
            );
            assert_eq!(
                frame.display_offset, 0,
                "the reveal left the viewport scrolled at {cols} columns"
            );
            assert_eq!(
                term.dump()
                    .replace('\n', "")
                    .matches("PS D:\\workspace\\cob-deck>")
                    .count(),
                1,
                "the prompt was duplicated or lost at {cols} columns"
            );
        }
    }

    #[test]
    fn reveal_does_not_insert_blank_scrollback_lines() {
        let mut term = Terminal::new(40, 8, 1000);
        term.feed(b"PS D:\\workspace\\cob-deck> ");
        assert!(term.resize(9, 8));
        // The repair consumes the prefix rows it reveals, so history may be
        // empty here. Without the length reduction the recycled blank row
        // stays as the oldest history line and `history` is one larger.
        let history = term.frame().history_size;

        // Scrolling to the oldest scrollback must not show a recycled blank row
        // ahead of the content.
        term.scroll(history as i32);
        let frame = term.frame();
        let first = frame
            .visible_text()
            .lines()
            .next()
            .unwrap_or("")
            .to_string();
        assert!(
            !first.trim().is_empty(),
            "reveal left a blank line at the oldest scrollback:\n{}",
            frame.visible_text()
        );
    }

    #[test]
    fn reveal_does_not_consume_a_styled_blank_tail() {
        let mut term = Terminal::new(40, 8, 1000);
        term.feed(b"PS D:\\workspace\\cob-deck> ");
        // A background-coloured row is not reclaimable whitespace; it must not
        // be rotated out of the viewport just to reveal the prefix.
        term.feed(b"\x1b[8;1H\x1b[44m                                        \x1b[0m");
        assert!(term.resize(9, 8));
        assert!(
            !term.term.grid_mut().reveal_wrapped_top_line(),
            "reveal consumed a styled blank row"
        );
        assert_eq!(
            term.dump()
                .replace('\n', "")
                .matches("PS D:\\workspace\\cob-deck>")
                .count(),
            1,
            "the styled blank row displaced the prompt"
        );
    }

    #[test]
    fn reveal_refuses_to_clamp_the_cursor_onto_text() {
        let mut term = Terminal::new(40, 8, 1000);
        term.feed(b"PS D:\\workspace\\cob-deck> ");
        assert!(term.resize(9, 8));
        // Move the prefix back into history and park the cursor on the bottom
        // blank row: revealing one row would clamp the cursor onto text.
        term.feed(b"\r\n\r\n\r\n\r\n\r\n\r\n");
        let before = term.dump();
        assert!(
            !term.term.grid_mut().reveal_wrapped_top_line(),
            "reveal clamped the cursor onto a different row"
        );
        assert_eq!(term.dump(), before, "the grid changed despite the refusal");
        let frame = term.frame();
        assert_eq!(
            frame.cursor.row as usize,
            frame.rows as usize - 1,
            "the cursor moved off its row"
        );
    }

    #[test]
    fn settle_repairs_after_the_repaint_quiet_window() {
        let mut term = Terminal::new(40, 8, 4000);
        term.feed(b"PS D:\\workspace\\cob-deck> ");
        assert!(term.resize(9, 8));

        term.note_pty_resize();
        let started = Instant::now();
        // Simulate the program's SIGWINCH repaint: the prompt prefix moves back
        // into history and the cursor is parked above the blank tail.
        term.feed(b"\r\n\r\n\r\n\r\n\r\n\r\n");
        term.feed(b"\x1b[4;1H");

        assert!(
            !term.settle_post_resize_repaint_at(started + Duration::from_millis(100)),
            "the repair ran before the minimum wait"
        );
        assert!(
            term.settle_post_resize_repaint_at(started + Duration::from_millis(300)),
            "the repair never ran after the repaint went quiet"
        );
        let visible = term.frame().visible_text();
        let first = visible.lines().find(|line| !line.trim().is_empty());
        assert!(
            first.is_some_and(|line| line.starts_with("PS D:")),
            "the repair did not reveal the prompt start:\n{visible}"
        );
        assert_eq!(
            term.dump()
                .replace('\n', "")
                .matches("PS D:\\workspace\\cob-deck>")
                .count(),
            1,
            "the repair duplicated or lost the prompt"
        );
        assert!(
            !term.settle_post_resize_repaint_at(started + Duration::from_millis(400)),
            "the repair was not one-shot"
        );
    }

    #[test]
    fn synchronized_status_repaint_and_flood_survive_resizes() {
        let mut term = Terminal::new(80, 24, 8000);
        let widths = [47u16, 120, 33, 100, 61, 140, 72, 80];
        for (i, width) in widths.iter().enumerate() {
            let marker = format!("ZSTATUS{i}");
            term.feed(b"\x1b[?2026h\x1b[24;1H\x1b[2K");
            term.feed(marker.as_bytes());
            assert!(term.synchronized(), "sync block did not start");
            assert!(
                !term.dump().contains(&marker),
                "partial synchronized status repaint reached the grid"
            );
            term.feed(b"\x1b[?2026l");
            assert!(!term.synchronized());
            assert!(term.dump().contains(&marker));

            for line in 0..60 {
                let id = i * 60 + line;
                term.feed(format!("#{id:04}#\r\n").as_bytes());
            }
            assert!(term.resize(*width, 24));
        }

        let dump = term.dump();
        for i in 0..(widths.len() * 60) {
            let needle = format!("#{i:04}#");
            assert_eq!(
                dump.matches(&needle).count(),
                1,
                "{needle} duplicated or missing"
            );
        }
        assert!(!dump.contains("2026"), "escape bytes reached the grid");
    }

    #[test]
    fn size_queries_report_the_painted_cell_metrics() {
        let mut term = Terminal::new(80, 24, 100);
        term.set_cell_size(9, 18);
        // CSI 14 t: text-area size = grid × cell size. (alacritty_terminal
        // does not parse CSI 16 t, so the cell query has no reply to fix.)
        let output = term.feed(b"\x1b[14t");
        assert_eq!(
            String::from_utf8_lossy(&output.pty_write),
            "\x1b[4;432;720t"
        );
    }

    #[test]
    fn a_custom_palette_reaches_every_frame_cell() {
        let mut term = Terminal::new(20, 2, 10);
        let before = term.frame().generation;
        let mut palette = Palette {
            foreground: Rgb::new(1, 2, 3),
            background: Rgb::new(4, 5, 6),
            ..Palette::default()
        };
        palette.ansi[1] = Rgb::new(200, 0, 0);
        palette.ansi[9] = Rgb::new(255, 128, 0);
        term.set_palette(palette);
        // The actor publishes on generation changes; a palette swap must make
        // the UI repaint instead of keeping the old colours on screen.
        assert!(term.frame().generation > before);

        term.feed(b"\x1b[31mR\x1b[1;31mB\x1b[0mD");
        let frame = term.frame();
        assert_eq!(frame.cells[0].ch, 'R');
        assert_eq!(frame.cells[0].fg, Rgb::new(200, 0, 0));
        // Bold ANSI red uses the bright slot.
        assert_eq!(frame.cells[1].fg, Rgb::new(255, 128, 0));
        // After SGR reset the default foreground and background apply, and
        // every cell (including untouched ones) carries the palette bg.
        assert_eq!(frame.cells[2].fg, Rgb::new(1, 2, 3));
        assert!(
            frame.cells.iter().all(|cell| cell.bg == Rgb::new(4, 5, 6)),
            "a cell kept the previous background"
        );
    }

    /// The renderer can only let a pane surface show through when it knows
    /// which cells never had an explicit background. SGR 49 returns to the
    /// default; an ANSI background or INVERSE must stay opaque.
    #[test]
    fn default_background_cells_are_marked() {
        let mut term = Terminal::new(10, 2, 10);
        term.feed(b"A\x1b[41mB\x1b[49mC\x1b[7mD");
        let frame = term.frame();
        assert!(frame.cells[0].bg_default, "plain output uses the pane base");
        assert!(!frame.cells[1].bg_default, "SGR 41 sets a real background");
        assert!(frame.cells[2].bg_default, "SGR 49 restores the default");
        assert!(!frame.cells[3].bg_default, "INVERSE paints the foreground");
        assert!(
            frame.cells[5].bg_default,
            "cells past the output still use the pane base"
        );
    }

    /// Windows' console host reports PowerShell's line editor with the console's
    /// legacy "grey on black" default attribute. A host that predates
    /// microsoft/terminal#6698 renders that as an explicit ANSI black
    /// background, and PSReadLine only re-sends the shortened line after
    /// Backspace, so the cells it stopped covering kept the black band. With
    /// `black_background_is_default` that background is the pane base again.
    #[test]
    fn powershell_legacy_default_background_does_not_paint_a_band() {
        // A prompt, five typed spaces, then one Backspace: the host repaints
        // the shorter line and leaves the last cell exactly as it was.
        let paint = concat!(
            "PS C:\\> ",
            "\x1b[40m     \x1b[0m",
            "\x1b[1;9H\x1b[40m    \x1b[0m",
            "\x1b[1;13H"
        )
        .as_bytes();

        let mut console = Terminal::new(20, 2, 10);
        console.feed(paint);
        let frame = console.frame();
        assert!(
            !frame.cells[8].bg_default,
            "the host really asked for ANSI black"
        );
        assert_eq!(frame.cells[8].bg, Palette::default().ansi[0]);

        let mut powershell = Terminal::new_with_options(
            20,
            2,
            10,
            crate::TerminalOptions {
                black_background_is_default: true,
                ..crate::TerminalOptions::default()
            },
        );
        powershell.feed(paint);
        let frame = powershell.frame();
        for col in 8..13 {
            assert!(
                frame.cells[col].bg_default,
                "column {col} must paint the pane base, not a black band"
            );
        }
    }

    #[test]
    fn sgr_58_underline_colour_reaches_the_frame() {
        let mut term = Terminal::new(10, 2, 10);
        term.feed(b"\x1b[4;58:2::255:0:0mX");
        let frame = term.frame();
        assert!(frame.cells[0].style.underline);
        assert_eq!(
            frame.cells[0].style.underline_color,
            Some(crate::color::Rgb::new(255, 0, 0))
        );
    }

    #[test]
    fn osc8_hyperlinks_cover_only_the_span() {
        let mut term = Terminal::new(20, 2, 10);
        term.feed(b"\x1b]8;;https://example.com\x1b\\go\x1b]8;;\x1b\\ there");
        let frame = term.frame();
        assert_eq!(frame.hyperlink(0, 0), Some("https://example.com"));
        assert_eq!(frame.hyperlink(0, 1), Some("https://example.com"));
        assert_eq!(frame.hyperlink(0, 3), None);
        assert_eq!(frame.hyperlink(9, 0), None);
    }

    #[test]
    fn tui_scroll_region_output_never_duplicates() {
        let mut term = Terminal::new(40, 10, 2000);
        // A status bar outside the scrolling region, as agent TUIs draw it.
        term.feed(b"\x1b[1;9r\x1b[9;1H");
        for id in 0..120 {
            term.feed(format!("#{id:04}#\r\n").as_bytes());
            if id % 10 == 9 {
                term.feed(b"\x1b[10;1H\x1b[2Kstatus\x1b[9;1H");
                let cols = 20 + (id % 50) as u16;
                assert!(term.resize(cols, 10));
            }
        }

        let dump = term.dump();
        for id in 0..120 {
            let needle = format!("#{id:04}#");
            assert!(
                dump.matches(&needle).count() <= 1,
                "{needle} duplicated by scroll-region output"
            );
        }
    }
}
