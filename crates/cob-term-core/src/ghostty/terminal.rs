//! libghostty-vt backed terminal.
//!
//! One writer, immutable
//! [`Frame`] snapshots, no second grid. The VT state itself lives in the
//! vendored native library; this module only marshals bytes in and frames out.
//!
//! The Ghostty handles are not `Send`/`Sync`, so a `Terminal` must be created
//! on the thread that will feed it (the session actor thread). This is why the
//! backend cannot be constructed before the actor thread starts.

use std::collections::HashSet;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::TerminalOptions;
use crate::color::{Palette, Rgb};
use crate::frame::{Cursor, CursorShape, Frame, FrameCell, GridRange, Modes, MouseMode, Style};

use super::sys;

/// One case-insensitive occurrence found by [`Terminal::search`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    /// Grid line: negative values are scrollback history, `0..` the screen.
    pub line: i32,
    /// First column of the match.
    pub start_col: usize,
    /// Last line of the match. Differs from `line` only when the match spans
    /// a soft-wrapped row boundary.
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

/// State shared with the synchronous effect callbacks.
///
/// Callbacks run inside `ghostty_terminal_vt_write`, on the same thread, and
/// must not call back into the terminal. They only append to these buffers.
#[derive(Default)]
struct Effects {
    pty_write: Vec<u8>,
    clipboard: Vec<String>,
    bell: bool,
    held: bool,
    color_scheme: i32,
    /// Painted cell metrics, mirrored here because the size callback is
    /// synchronous and cannot borrow the owning `Terminal`.
    cols: u16,
    rows: u16,
    cell_width: u16,
    cell_height: u16,
}

unsafe extern "C" fn on_write_pty(
    _terminal: sys::GhosttyTerminal,
    userdata: *mut c_void,
    data: *const u8,
    len: usize,
) {
    unsafe {
        let effects = &mut *(userdata as *mut Effects);
        effects
            .pty_write
            .extend_from_slice(std::slice::from_raw_parts(data, len));
    }
}

unsafe extern "C" fn on_bell(_terminal: sys::GhosttyTerminal, userdata: *mut c_void) {
    unsafe {
        (*(userdata as *mut Effects)).bell = true;
    }
}

unsafe extern "C" fn on_size(
    _terminal: sys::GhosttyTerminal,
    userdata: *mut c_void,
    out: *mut sys::SizeReportSize,
) -> bool {
    unsafe {
        let effects = &*(userdata as *const Effects);
        *out = sys::SizeReportSize {
            rows: effects.rows,
            columns: effects.cols,
            cell_width: effects.cell_width as u32,
            cell_height: effects.cell_height as u32,
        };
    }
    true
}

unsafe extern "C" fn on_color_scheme(
    _terminal: sys::GhosttyTerminal,
    userdata: *mut c_void,
    out: *mut i32,
) -> bool {
    unsafe {
        *out = (*(userdata as *const Effects)).color_scheme;
    }
    true
}

unsafe extern "C" fn on_xtversion(
    _terminal: sys::GhosttyTerminal,
    _userdata: *mut c_void,
) -> sys::StringRef {
    // The terminal identity must match TERM_PROGRAM; the product name has one
    // authority.
    let name = cob_brand::NAME.as_bytes();
    sys::StringRef {
        ptr: name.as_ptr(),
        len: name.len(),
    }
}

unsafe extern "C" fn on_render_hold(
    _terminal: sys::GhosttyTerminal,
    userdata: *mut c_void,
    held: bool,
) {
    unsafe {
        (*(userdata as *mut Effects)).held = held;
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ClipboardContent {
    mime: sys::StringRef,
    data: sys::StringRef,
}

#[repr(C)]
struct ClipboardWrite {
    location: i32,
    _pad: i32,
    contents: *const ClipboardContent,
    contents_len: usize,
    name: sys::StringRef,
    granted: bool,
    can_remember: bool,
    _pad2: [u8; 6],
    ctx: *const c_void,
    reply: Option<unsafe extern "C" fn(*const ClipboardWrite, *const ClipboardReply)>,
}

#[repr(C)]
struct ClipboardReply {
    size: usize,
    result: i32,
    remember: bool,
}

unsafe extern "C" fn on_clipboard_write(
    _terminal: sys::GhosttyTerminal,
    userdata: *mut c_void,
    write: *const c_void,
) {
    unsafe {
        let write = &*(write as *const ClipboardWrite);
        let effects = &mut *(userdata as *mut Effects);
        if !write.contents.is_null() {
            for index in 0..write.contents_len {
                let content = &*write.contents.add(index);
                if content.data.ptr.is_null() || content.data.len == 0 {
                    continue;
                }
                let bytes = std::slice::from_raw_parts(content.data.ptr, content.data.len);
                effects
                    .clipboard
                    .push(String::from_utf8_lossy(bytes).into_owned());
                break;
            }
        }
        // The host always accepts the store: the UI owns clipboard policy and
        // writes asynchronously, so the reply only means "taken".
        if let Some(reply) = write.reply {
            let answer = ClipboardReply {
                size: std::mem::size_of::<ClipboardReply>(),
                result: 0,
                remember: false,
            };
            reply(write as *const ClipboardWrite, &answer);
        }
    }
}

#[derive(Default)]
struct FeedScan {
    win32_input: Option<bool>,
    hold_start: bool,
    hold_end: bool,
}

/// Incremental scanner for the sequences the VT kernel does not track.
///
/// DECSET 9001 (ConPTY Win32 input mode) is not in Ghostty's mode table, and
/// the render-hold flag is a callback rather than queryable state, so the
/// backend watches the byte stream for both.
#[derive(Default)]
struct FeedScanner {
    tail: Vec<u8>,
}

impl FeedScanner {
    fn scan(&mut self, bytes: &[u8]) -> FeedScan {
        let mut scan = FeedScan::default();
        let mut all = Vec::with_capacity(self.tail.len() + bytes.len());
        all.extend_from_slice(&self.tail);
        all.extend_from_slice(bytes);

        let mut index = 0;
        while index + 2 < all.len() {
            if all[index] == 0x1b && all[index + 1] == b'[' && all[index + 2] == b'?' {
                let digits = index + 3;
                let mut end = digits;
                while end < all.len() && all[end].is_ascii_digit() {
                    end += 1;
                }
                if end < all.len() && (all[end] == b'h' || all[end] == b'l') {
                    let number = std::str::from_utf8(&all[digits..end])
                        .ok()
                        .and_then(|text| text.parse::<u32>().ok());
                    match (number, all[end]) {
                        (Some(9001), b'h') => scan.win32_input = Some(true),
                        (Some(9001), b'l') => scan.win32_input = Some(false),
                        (Some(2026), b'h') => scan.hold_start = true,
                        (Some(2026), b'l') => scan.hold_end = true,
                        _ => {}
                    }
                    index = end + 1;
                    continue;
                }
            }
            index += 1;
        }

        let keep = all.len().saturating_sub(8);
        self.tail.clear();
        self.tail.extend_from_slice(&all[keep..]);
        scan
    }
}

pub struct Terminal {
    terminal: NonNull<c_void>,
    render_state: NonNull<c_void>,
    row_iterator: NonNull<c_void>,
    row_cells: NonNull<c_void>,
    search: Option<NonNull<c_void>>,
    effects: Box<Effects>,
    cols: u16,
    rows: u16,
    cell_width: u16,
    cell_height: u16,
    palette: Palette,
    /// Paint an explicit ANSI black background as the default background. See
    /// [`TerminalOptions::black_background_is_default`](crate::TerminalOptions).
    black_background_is_default: bool,
    generation: u64,
    last_output: Instant,
    held: bool,
    hold_since: Option<Instant>,
    /// The picture captured when the application entered a synchronized
    /// update. The grid keeps changing underneath; this is what the UI sees
    /// until the hold is released.
    hold_frame: Option<Frame>,
    scanner: FeedScanner,
    win32_input: bool,
}

// A `Terminal` owns three native handles and a userdata pointer. Moving it to
// another thread would violate libghostty-vt's single-writer contract, so it is
// deliberately neither `Send` nor `Sync`; the raw pointers already enforce it.

impl Terminal {
    pub fn new(cols: u16, rows: u16, scrollback: usize) -> Self {
        Self::new_with_options(cols, rows, scrollback, TerminalOptions::default())
    }

    pub fn new_with_options(
        cols: u16,
        rows: u16,
        scrollback: usize,
        options: TerminalOptions,
    ) -> Self {
        let cols = cols.max(2);
        let rows = rows.max(1);
        sys::assert_layouts();

        unsafe {
            let mut terminal: sys::GhosttyTerminal = std::ptr::null_mut();
            let result = sys::ghostty_terminal_new(std::ptr::null(), &mut terminal, cols, rows);
            assert_eq!(
                result,
                sys::SUCCESS,
                "libghostty-vt terminal allocation failed ({result})"
            );
            let terminal = NonNull::new(terminal).expect("libghostty-vt returned a null terminal");

            let mut render_state: sys::GhosttyRenderState = std::ptr::null_mut();
            let result = sys::ghostty_render_state_new(std::ptr::null(), &mut render_state);
            assert_eq!(
                result,
                sys::SUCCESS,
                "libghostty-vt render state allocation failed ({result})"
            );
            let render_state =
                NonNull::new(render_state).expect("libghostty-vt returned a null render state");

            let mut row_iterator: sys::GhosttyRenderStateRowIterator = std::ptr::null_mut();
            sys::ghostty_render_state_row_iterator_new(std::ptr::null(), &mut row_iterator);
            let row_iterator = NonNull::new(row_iterator).expect("row iterator allocation failed");

            let mut row_cells: sys::GhosttyRenderStateRowCells = std::ptr::null_mut();
            sys::ghostty_render_state_row_cells_new(std::ptr::null(), &mut row_cells);
            let row_cells = NonNull::new(row_cells).expect("row cells allocation failed");

            let mut effects = Box::new(Effects {
                cols,
                rows,
                ..Effects::default()
            });
            let userdata = effects.as_mut() as *mut Effects as *mut c_void;
            let handle = terminal.as_ptr();
            let set = |option: i32, value: *const c_void| {
                let result = sys::ghostty_terminal_set(handle, option, value);
                assert_eq!(
                    result,
                    sys::SUCCESS,
                    "ghostty_terminal_set({option}) failed"
                );
            };
            set(sys::opt::USERDATA, userdata);
            set(sys::opt::WRITE_PTY, on_write_pty as *const c_void);
            set(sys::opt::BELL, on_bell as *const c_void);
            set(sys::opt::SIZE, on_size as *const c_void);
            set(sys::opt::COLOR_SCHEME, on_color_scheme as *const c_void);
            set(sys::opt::XTVERSION, on_xtversion as *const c_void);
            set(sys::opt::RENDER_HOLD, on_render_hold as *const c_void);
            set(
                sys::opt::CLIPBOARD_WRITE,
                on_clipboard_write as *const c_void,
            );

            // Ghostty's defaults are a 10,000-byte page-rounded byte cap and no
            // line cap. CobDeck has always kept `scrollback` lines, so set both.
            let bytes: usize = usize::MAX;
            set(
                sys::opt::SCROLLBACK_MAX_BYTES,
                &bytes as *const usize as *const c_void,
            );
            if scrollback > 0 {
                set(
                    sys::opt::SCROLLBACK_MAX_LINES,
                    &scrollback as *const usize as *const c_void,
                );
            }
            let pull = options.resize_pull_scrollback;
            set(
                sys::opt::RESIZE_PULL_SCROLLBACK,
                &pull as *const bool as *const c_void,
            );

            // Grapheme clustering (DEC 2027) is on by default: `FrameCell`
            // carries the whole cluster, so a ZWJ emoji family paints as one
            // glyph instead of split cells. Applications can still toggle it.
            let grapheme_clusters = sys::ModeConfig {
                mode: 2027,
                value: true,
            };
            let result = sys::ghostty_terminal_set(
                handle,
                sys::opt::MODE_DEFAULT,
                &grapheme_clusters as *const sys::ModeConfig as *const c_void,
            );
            assert_eq!(
                result,
                sys::SUCCESS,
                "libghostty-vt rejected the grapheme-cluster default ({result})"
            );

            let mut terminal = Self {
                terminal,
                render_state,
                row_iterator,
                row_cells,
                search: None,
                effects,
                cols,
                rows,
                cell_width: 0,
                cell_height: 0,
                palette: Palette::default(),
                black_background_is_default: options.black_background_is_default,
                generation: 0,
                last_output: Instant::now(),
                held: false,
                hold_since: None,
                hold_frame: None,
                scanner: FeedScanner::default(),
                win32_input: false,
            };
            terminal.push_palette();
            terminal
        }
    }

    fn push_palette(&mut self) {
        let palette = &self.palette;
        self.effects.color_scheme = color_scheme_for(palette.background);
        let fg = sys::ColorRgb {
            r: palette.foreground.r,
            g: palette.foreground.g,
            b: palette.foreground.b,
        };
        let bg = sys::ColorRgb {
            r: palette.background.r,
            g: palette.background.g,
            b: palette.background.b,
        };
        let cursor = sys::ColorRgb {
            r: palette.cursor.r,
            g: palette.cursor.g,
            b: palette.cursor.b,
        };
        let mut table = [sys::ColorRgb::default(); 256];
        for (index, slot) in table.iter_mut().enumerate() {
            let color = palette.indexed(index as u8);
            *slot = sys::ColorRgb {
                r: color.r,
                g: color.g,
                b: color.b,
            };
        }
        unsafe {
            let handle = self.terminal.as_ptr();
            sys::ghostty_terminal_set(
                handle,
                sys::opt::COLOR_FOREGROUND,
                &fg as *const sys::ColorRgb as *const c_void,
            );
            sys::ghostty_terminal_set(
                handle,
                sys::opt::COLOR_BACKGROUND,
                &bg as *const sys::ColorRgb as *const c_void,
            );
            sys::ghostty_terminal_set(
                handle,
                sys::opt::COLOR_CURSOR,
                &cursor as *const sys::ColorRgb as *const c_void,
            );
            sys::ghostty_terminal_set(
                handle,
                sys::opt::COLOR_PALETTE,
                table.as_ptr() as *const c_void,
            );
        }
    }

    /// Record the painted cell size so CSI 14/16/18/19 replies carry pixels.
    ///
    /// The kernel must be told even when the grid dimensions did not change,
    /// or a size query keeps answering with stale pixel values.
    pub fn set_cell_size(&mut self, width: u16, height: u16) {
        self.cell_width = width;
        self.cell_height = height;
        self.effects.cell_width = width;
        self.effects.cell_height = height;
        unsafe {
            sys::ghostty_terminal_resize(
                self.terminal.as_ptr(),
                self.cols,
                self.rows,
                width as u32,
                height as u32,
            );
        }
        self.generation += 1;
    }

    pub fn cell_size(&self) -> (u16, u16) {
        (self.cell_width, self.cell_height)
    }

    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    pub fn set_palette(&mut self, palette: Palette) {
        self.palette = palette;
        self.push_palette();
        self.generation += 1;
    }

    /// Whether the program enabled DECSET 2031 and requests an unsolicited
    /// color-scheme report after palette changes.
    pub fn reports_color_scheme(&self) -> bool {
        self.mode_enabled(sys::MODE_REPORT_COLOR_SCHEME)
    }

    /// The unsolicited color-scheme report a program requested with DECSET
    /// 2031. Hosts send this after the palette changes so a running TUI can
    /// update its own light/dark styling without restarting.
    pub fn color_scheme_report(&self) -> Option<Vec<u8>> {
        if !self.reports_color_scheme() {
            return None;
        }
        let mut report = [0u8; 16];
        let mut written = 0usize;
        let result = unsafe {
            sys::ghostty_color_scheme_report_encode(
                self.effects.color_scheme,
                report.as_mut_ptr(),
                report.len(),
                &mut written,
            )
        };
        if result != sys::SUCCESS {
            debug_assert!(
                false,
                "libghostty-vt could not encode a color-scheme report ({result})"
            );
            return None;
        }
        Some(report[..written].to_vec())
    }

    /// Feed raw PTY/SSH bytes. Must be called from the session thread only.
    pub fn feed(&mut self, bytes: &[u8]) -> TerminalOutput {
        if bytes.is_empty() {
            return TerminalOutput::default();
        }
        let scan = self.scanner.scan(bytes);
        if let Some(value) = scan.win32_input {
            self.win32_input = value;
        }
        if scan.hold_start && !self.held {
            // Capture the pre-hold picture before the kernel applies the bytes
            // that follow the hold prefix. `frame()` serves this until release.
            self.hold_frame = Some(self.build_frame());
            self.hold_since = Some(Instant::now());
        }
        unsafe {
            sys::ghostty_terminal_vt_write(self.terminal.as_ptr(), bytes.as_ptr(), bytes.len());
        }
        self.held = self.effects.held;
        if !self.held {
            self.hold_frame = None;
            self.hold_since = None;
        } else if scan.hold_start && self.hold_since.is_none() {
            self.hold_since = Some(Instant::now());
        }
        if scan.hold_end {
            self.hold_frame = None;
            self.hold_since = None;
        }
        self.last_output = Instant::now();
        self.generation += 1;
        self.drain_effects()
    }

    fn drain_effects(&mut self) -> TerminalOutput {
        TerminalOutput {
            pty_write: std::mem::take(&mut self.effects.pty_write),
            clipboard: std::mem::take(&mut self.effects.clipboard),
            bell: std::mem::replace(&mut self.effects.bell, false),
        }
    }

    /// Resize the emulator grid (and pixel metrics).
    pub fn resize(&mut self, cols: u16, rows: u16) -> bool {
        let cols = cols.max(2);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return false;
        }
        let result = unsafe {
            sys::ghostty_terminal_resize(
                self.terminal.as_ptr(),
                cols,
                rows,
                self.cell_width as u32,
                self.cell_height as u32,
            )
        };
        if result != sys::SUCCESS {
            // Keep the old size; the caller's ordered queue will retry.
            return false;
        }
        self.cols = cols;
        self.rows = rows;
        self.effects.cols = cols;
        self.effects.rows = rows;
        self.generation += 1;
        true
    }

    /// The Ghostty reflow has no post-resize visibility repair, so these are
    /// recorded no-ops.
    pub fn note_pty_resize(&mut self) {}

    pub fn settle_post_resize_repaint(&mut self) -> bool {
        false
    }

    pub fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    pub fn modes(&self) -> Modes {
        let query = |mode: u16| self.mode_enabled(mode);
        let mouse_mode = if query(1003) {
            MouseMode::Motion
        } else if query(1002) {
            MouseMode::Drag
        } else if query(1000) {
            MouseMode::Click
        } else {
            MouseMode::Off
        };
        // `ACTIVE_SCREEN` writes a `GhosttyTerminalScreen` (a C enum, four
        // bytes). Reading it into a `bool` let the library overwrite three
        // neighbouring stack bytes, which showed up as a garbage mouse mode:
        // Codex enables `?1003;1006h`, yet the wheel fell through to the
        // alternate-screen Up/Down path.
        let mut screen: i32 = sys::SCREEN_PRIMARY;
        unsafe {
            sys::ghostty_terminal_get(
                self.terminal.as_ptr(),
                sys::data::ACTIVE_SCREEN,
                &mut screen as *mut i32 as *mut c_void,
            );
        }
        let alternate_screen = screen == sys::SCREEN_ALTERNATE;
        let mut kitty_keyboard = 0u8;
        unsafe {
            sys::ghostty_terminal_get(
                self.terminal.as_ptr(),
                sys::data::KITTY_KEYBOARD_FLAGS,
                &mut kitty_keyboard as *mut u8 as *mut c_void,
            );
        }
        Modes {
            app_cursor: query(1),
            bracketed_paste: query(2004),
            mouse_mode,
            sgr_mouse: query(1006),
            alternate_screen,
            show_cursor: query(25),
            focus_events: query(1004),
            win32_input: self.win32_input,
            kitty_keyboard,
        }
    }

    fn mode_enabled(&self, mode: u16) -> bool {
        let mut config = sys::ModeConfig { mode, value: false };
        let result = unsafe {
            sys::ghostty_terminal_get(
                self.terminal.as_ptr(),
                sys::data::MODE,
                &mut config as *mut sys::ModeConfig as *mut c_void,
            )
        };
        result == sys::SUCCESS && config.value
    }

    /// True while the application is inside a DEC 2026 synchronized update.
    pub fn synchronized(&self) -> bool {
        self.held
    }

    /// Abort a synchronized update whose 150 ms deadline has passed.
    ///
    /// The kernel stores the mode; unlike `vte` it does not buffer the block,
    /// so the host must both supply the deadline and freeze the picture.
    /// Releasing is one `CSI ? 2026 l` write, which mirrors what the program
    /// would have sent.
    pub fn flush_sync_if_expired(&mut self) -> Option<TerminalOutput> {
        const SYNC_TIMEOUT: Duration = Duration::from_millis(150);
        let since = self.hold_since?;
        if since.elapsed() < SYNC_TIMEOUT {
            return None;
        }
        self.flush_sync()
    }

    /// Flush a synchronized update immediately, e.g. when the session ends.
    pub fn flush_sync(&mut self) -> Option<TerminalOutput> {
        if !self.held {
            return None;
        }
        let release = b"\x1b[?2026l";
        unsafe {
            sys::ghostty_terminal_vt_write(self.terminal.as_ptr(), release.as_ptr(), release.len());
        }
        self.held = self.effects.held;
        self.hold_frame = None;
        self.hold_since = None;
        self.generation += 1;
        Some(self.drain_effects())
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Scroll the viewport. Positive values move into history (up).
    pub fn scroll(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        // Ghostty's delta is negative for "up"; CobDeck's is positive.
        let value = sys::ScrollViewport {
            tag: sys::SCROLL_DELTA,
            value: sys::ScrollValue {
                delta: -(delta as isize),
            },
        };
        let result =
            unsafe { sys::ghostty_terminal_scroll_viewport(self.terminal.as_ptr(), value) };
        if result == sys::SUCCESS {
            self.generation += 1;
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        let value = sys::ScrollViewport {
            tag: sys::SCROLL_BOTTOM,
            value: sys::ScrollValue { padding: [0; 2] },
        };
        unsafe { sys::ghostty_terminal_scroll_viewport(self.terminal.as_ptr(), value) };
        self.generation += 1;
    }

    /// Scroll so `offset` lines of history sit above the viewport: `0` is the
    /// live screen, `history_size` puts the oldest line at the top.
    pub fn scroll_to(&mut self, offset: usize) {
        let (history, current) = self.scroll_metrics();
        let target = offset.min(history);
        if target == current {
            return;
        }
        // Ghostty's absolute row is the first visible row in the scrollable
        // area: the live screen starts at `history` when the viewport is at the
        // bottom.
        let row = history.saturating_sub(target);
        let value = sys::ScrollViewport {
            tag: sys::SCROLL_ROW,
            value: sys::ScrollValue { row },
        };
        let result =
            unsafe { sys::ghostty_terminal_scroll_viewport(self.terminal.as_ptr(), value) };
        if result == sys::SUCCESS {
            self.generation += 1;
        }
    }

    pub fn scroll_display_offset(&self) -> usize {
        self.scroll_metrics().1
    }

    /// Number of physical lines in scrollback plus the live viewport.
    ///
    /// Absolute line indices (`history_size + viewport_row - display_offset`)
    /// stay stable as lines move from the screen into history, which lets the
    /// session actor attach timestamps without changing the terminal grid.
    pub fn total_rows(&self) -> usize {
        let (history, _) = self.scroll_metrics();
        history + self.rows as usize
    }

    /// `(history_size, display_offset)` from the scrollbar.
    fn scroll_metrics(&self) -> (usize, usize) {
        let mut bar = sys::Scrollbar::default();
        let result = unsafe {
            sys::ghostty_terminal_get(
                self.terminal.as_ptr(),
                sys::data::SCROLLBAR,
                &mut bar as *mut sys::Scrollbar as *mut c_void,
            )
        };
        if result != sys::SUCCESS || bar.total < self.rows as u64 {
            return (0, 0);
        }
        let history = bar.total.saturating_sub(self.rows as u64) as usize;
        let live_offset = bar.total.saturating_sub(bar.len);
        let display = live_offset.saturating_sub(bar.offset) as usize;
        (history, display)
    }

    /// Build a complete frame for the UI.
    pub fn frame(&mut self) -> Frame {
        if self.held
            && let Some(cache) = &self.hold_frame
        {
            return cache.clone();
        }
        self.build_frame()
    }

    fn update_render_state(&self) {
        unsafe {
            sys::ghostty_render_state_update(self.render_state.as_ptr(), self.terminal.as_ptr());
        }
    }

    fn build_frame(&mut self) -> Frame {
        self.update_render_state();
        let cols = self.cols as usize;
        let rows = self.rows as usize;
        let mut cells = vec![FrameCell::default(); cols * rows];
        let mut wrapped_rows = vec![false; rows];
        let mut hyperlinks: Vec<(u32, Arc<str>)> = Vec::new();
        let palette = self.palette;

        unsafe {
            let mut iterator = self.row_iterator.as_ptr();
            sys::ghostty_render_state_get(
                self.render_state.as_ptr(),
                sys::render_data::ROW_ITERATOR,
                &mut iterator as *mut sys::GhosttyRenderStateRowIterator as *mut c_void,
            );
            let mut cells_handle = self.row_cells.as_ptr();
            let mut row_index = 0usize;
            while sys::ghostty_render_state_row_iterator_next(iterator) {
                if row_index >= rows {
                    break;
                }
                sys::ghostty_render_state_row_get(
                    iterator,
                    sys::row_data::CELLS,
                    &mut cells_handle as *mut sys::GhosttyRenderStateRowCells as *mut c_void,
                );
                let mut raw_row = 0;
                sys::ghostty_render_state_row_get(
                    iterator,
                    sys::row_data::RAW,
                    &mut raw_row as *mut sys::GhosttyRow as *mut c_void,
                );
                let mut wrapped = false;
                if sys::ghostty_row_get(
                    raw_row,
                    sys::screen_row_data::WRAP,
                    &mut wrapped as *mut bool as *mut c_void,
                ) == sys::SUCCESS
                {
                    wrapped_rows[row_index] = wrapped;
                }
                let mut column = 0usize;
                while sys::ghostty_render_state_row_cells_next(cells_handle) {
                    if column >= cols {
                        break;
                    }
                    self.read_cell(
                        cells_handle,
                        row_index,
                        column,
                        &mut cells,
                        &mut hyperlinks,
                        &palette,
                    );
                    column += 1;
                }
                row_index += 1;
            }
        }

        let mut cursor = Cursor::default();
        let cursor_shape;
        let mut cursor_blink = false;
        let mut cursor_visible_mode = false;
        let mut viewport_has_value = false;
        let mut cursor_x = 0u16;
        let mut cursor_y = 0u16;
        let mut wide_tail = false;
        unsafe {
            let handle = self.render_state.as_ptr();
            let get = |key: i32, out: *mut c_void| {
                sys::ghostty_render_state_get(handle, key, out);
            };
            get(
                sys::render_data::CURSOR_VISIBLE,
                &mut cursor_visible_mode as *mut bool as *mut c_void,
            );
            get(
                sys::render_data::CURSOR_BLINKING,
                &mut cursor_blink as *mut bool as *mut c_void,
            );
            get(
                sys::render_data::CURSOR_VIEWPORT_HAS_VALUE,
                &mut viewport_has_value as *mut bool as *mut c_void,
            );
            get(
                sys::render_data::CURSOR_VIEWPORT_X,
                &mut cursor_x as *mut u16 as *mut c_void,
            );
            get(
                sys::render_data::CURSOR_VIEWPORT_Y,
                &mut cursor_y as *mut u16 as *mut c_void,
            );
            get(
                sys::render_data::CURSOR_VIEWPORT_WIDE_TAIL,
                &mut wide_tail as *mut bool as *mut c_void,
            );
            let mut style: i32 = sys::CURSOR_STYLE_BLOCK;
            get(
                sys::render_data::CURSOR_VISUAL_STYLE,
                &mut style as *mut i32 as *mut c_void,
            );
            cursor_shape = match style {
                sys::CURSOR_STYLE_BAR => CursorShape::Beam,
                sys::CURSOR_STYLE_UNDERLINE => CursorShape::Underline,
                _ => CursorShape::Block,
            };
        }
        if viewport_has_value {
            cursor.col = if wide_tail {
                cursor_x.saturating_sub(1)
            } else {
                cursor_x
            };
            cursor.row = cursor_y;
            cursor.visible = cursor_visible_mode;
        }
        cursor.shape = cursor_shape;
        cursor.blinking = cursor_blink;

        let (history_size, display_offset) = self.scroll_metrics();
        let modes = self.modes();
        Frame {
            cols: self.cols,
            rows: self.rows,
            cells,
            wrapped_rows,
            cursor,
            display_offset,
            history_size,
            modes,
            generation: self.generation,
            hyperlinks,
            row_timestamps: Vec::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn read_cell(
        &self,
        cells: sys::GhosttyRenderStateRowCells,
        row: usize,
        column: usize,
        out: &mut [FrameCell],
        hyperlinks: &mut Vec<(u32, Arc<str>)>,
        palette: &Palette,
    ) {
        unsafe {
            let mut style = sys::Style::default();
            sys::ghostty_render_state_row_cells_get(
                cells,
                sys::cell_data::STYLE,
                &mut style as *mut sys::Style as *mut c_void,
            );
            let mut packed: sys::GhosttyCell = 0;
            sys::ghostty_render_state_row_cells_get(
                cells,
                sys::cell_data::RAW,
                &mut packed as *mut sys::GhosttyCell as *mut c_void,
            );
            let mut wide = sys::CELL_WIDE_NARROW;
            sys::ghostty_cell_get(
                packed,
                sys::packed_data::WIDE,
                &mut wide as *mut i32 as *mut c_void,
            );

            let mut text_buffer = [0u8; 128];
            let mut buffer = sys::Buffer {
                ptr: text_buffer.as_mut_ptr(),
                cap: text_buffer.len(),
                len: 0,
            };
            let result = sys::ghostty_render_state_row_cells_get(
                cells,
                sys::cell_data::GRAPHEMES_UTF8,
                &mut buffer as *mut sys::Buffer as *mut c_void,
            );
            let text = if result == sys::SUCCESS && buffer.len <= text_buffer.len() {
                &text_buffer[..buffer.len]
            } else {
                &[][..]
            };
            let mut chars = std::str::from_utf8(text).unwrap_or("").chars();
            let ch = chars.next().unwrap_or(' ');
            // DEC 2027 keeps a whole ZWJ cluster in one cell, so the tail is
            // not capped: an empty iterator collects to a slice with no
            // allocation, which is what ordinary cells pay.
            let zero: Box<[char]> = chars.collect();
            let resolved = resolve_style(&style, palette, self.black_background_is_default);
            let index = row * self.cols as usize + column;
            out[index] = FrameCell {
                ch,
                zero,
                fg: resolved.fg,
                bg: resolved.bg,
                fg_cached: resolved.fg_cached,
                bg_cached: resolved.bg_cached,
                bg_default: resolved.bg_default,
                style: resolved.style,
                wide: wide == sys::CELL_WIDE_WIDE,
                spacer: matches!(
                    wide,
                    sys::CELL_WIDE_SPACER_TAIL | sys::CELL_WIDE_SPACER_HEAD
                ),
            };

            let mut has_link = false;
            sys::ghostty_cell_get(
                packed,
                sys::packed_data::HAS_HYPERLINK,
                &mut has_link as *mut bool as *mut c_void,
            );
            if has_link && let Some(uri) = self.hyperlink_at(row, column) {
                hyperlinks.push((index as u32, uri));
            }
        }
    }

    fn hyperlink_at(&self, row: usize, column: usize) -> Option<Arc<str>> {
        let point = sys::Point {
            tag: sys::POINT_TAG_VIEWPORT,
            value: sys::PointValue {
                coordinate: sys::PointCoordinate {
                    x: column as u16,
                    y: row as u32,
                },
            },
        };
        let mut grid_ref = sys::GridRef::default();
        unsafe {
            let result =
                sys::ghostty_terminal_grid_ref(self.terminal.as_ptr(), point, &mut grid_ref);
            if result != sys::SUCCESS {
                return None;
            }
            let mut buffer = vec![0u8; 256];
            let mut written = 0usize;
            let result = sys::ghostty_grid_ref_hyperlink_uri(
                &grid_ref,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut written,
            );
            if result != sys::SUCCESS {
                return None;
            }
            Some(Arc::from(
                String::from_utf8_lossy(&buffer[..written]).into_owned(),
            ))
        }
    }

    /// The live screen as text, top row first.
    pub fn visible_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        self.visible_lines_into(&mut lines);
        lines
    }

    /// [`Self::visible_lines`] into a reusable buffer.
    ///
    /// The kernel exposes viewport coordinates, so the viewport is pinned to
    /// the live screen for the read and restored afterwards; agent detection
    /// must not read what the user scrolled back to.
    pub fn visible_lines_into(&self, lines: &mut Vec<String>) {
        let (_, offset) = self.scroll_metrics();
        let mut restore = None;
        if offset != 0 {
            let mut bar = sys::Scrollbar::default();
            unsafe {
                sys::ghostty_terminal_get(
                    self.terminal.as_ptr(),
                    sys::data::SCROLLBAR,
                    &mut bar as *mut sys::Scrollbar as *mut c_void,
                );
                let value = sys::ScrollViewport {
                    tag: sys::SCROLL_BOTTOM,
                    value: sys::ScrollValue { padding: [0; 2] },
                };
                sys::ghostty_terminal_scroll_viewport(self.terminal.as_ptr(), value);
            }
            restore = Some(bar.offset);
        }
        let mut rows = Vec::new();
        self.read_viewport_text(&mut rows);
        if let Some(offset) = restore {
            let value = sys::ScrollViewport {
                tag: sys::SCROLL_ROW,
                value: sys::ScrollValue {
                    row: offset as usize,
                },
            };
            unsafe {
                sys::ghostty_terminal_scroll_viewport(self.terminal.as_ptr(), value);
            }
        }
        lines.truncate(rows.len());
        while lines.len() < rows.len() {
            lines.push(String::new());
        }
        for (target, row) in lines.iter_mut().zip(rows) {
            target.clear();
            target.push_str(&row);
        }
    }

    fn read_viewport_text(&self, out: &mut Vec<String>) {
        self.update_render_state();
        out.clear();
        unsafe {
            let mut iterator = self.row_iterator.as_ptr();
            sys::ghostty_render_state_get(
                self.render_state.as_ptr(),
                sys::render_data::ROW_ITERATOR,
                &mut iterator as *mut sys::GhosttyRenderStateRowIterator as *mut c_void,
            );
            let mut cells_handle = self.row_cells.as_ptr();
            let mut text = String::new();
            let mut text_buffer = vec![0u8; 256];
            while sys::ghostty_render_state_row_iterator_next(iterator) {
                sys::ghostty_render_state_row_get(
                    iterator,
                    sys::row_data::CELLS,
                    &mut cells_handle as *mut sys::GhosttyRenderStateRowCells as *mut c_void,
                );
                text.clear();
                while sys::ghostty_render_state_row_cells_next(cells_handle) {
                    let mut packed: sys::GhosttyCell = 0;
                    sys::ghostty_render_state_row_cells_get(
                        cells_handle,
                        sys::cell_data::RAW,
                        &mut packed as *mut sys::GhosttyCell as *mut c_void,
                    );
                    let mut wide = sys::CELL_WIDE_NARROW;
                    sys::ghostty_cell_get(
                        packed,
                        sys::packed_data::WIDE,
                        &mut wide as *mut i32 as *mut c_void,
                    );
                    if matches!(
                        wide,
                        sys::CELL_WIDE_SPACER_TAIL | sys::CELL_WIDE_SPACER_HEAD
                    ) {
                        continue;
                    }
                    let mut buffer = sys::Buffer {
                        ptr: text_buffer.as_mut_ptr(),
                        cap: text_buffer.len(),
                        len: 0,
                    };
                    let result = sys::ghostty_render_state_row_cells_get(
                        cells_handle,
                        sys::cell_data::GRAPHEMES_UTF8,
                        &mut buffer as *mut sys::Buffer as *mut c_void,
                    );
                    if result != sys::SUCCESS {
                        continue;
                    }
                    if buffer.len <= text_buffer.len() {
                        let bytes = &text_buffer[..buffer.len];
                        if let Ok(value) = std::str::from_utf8(bytes) {
                            if value.is_empty() {
                                // Blank cells carry no grapheme; the frame
                                // renderer draws them as a space, so the text
                                // view must keep that column too.
                                text.push(' ');
                            } else {
                                text.push_str(value);
                            }
                        }
                    }
                }
                out.push(text.trim_end().to_string());
            }
        }
    }

    /// Plain text for a scrollback-stable cell range.
    ///
    /// Unlike a [`Frame`], which only carries the visible viewport, this reads
    /// history rows as well as the active screen. The kernel's formatter
    /// joins soft-wrapped rows and trims trailing padding per logical line,
    /// matching Ghostty's copy behaviour.
    pub fn text_in_range(&self, range: GridRange) -> Option<String> {
        let cols = self.cols as usize;
        if cols == 0 || self.rows == 0 {
            return None;
        }
        let (history, _) = self.scroll_metrics();
        let total = history.checked_add(self.rows as usize)?;
        if total == 0 {
            return None;
        }
        let (start, end) = if range.start <= range.end {
            (range.start, range.end)
        } else {
            (range.end, range.start)
        };
        let first_row = start.0.max(0);
        let last_row = end.0.min(total as isize - 1);
        if first_row > last_row {
            return None;
        }
        let start_col = start.1.min(cols - 1);
        let end_col = end.1.min(cols - 1);
        let start_ref = self.grid_ref_at(first_row as usize, start_col, history)?;
        let end_ref = self.grid_ref_at(last_row as usize, end_col, history)?;
        let selection = sys::Selection {
            start: start_ref,
            end: end_ref,
            rectangle: false,
        };
        let mut formatter: sys::GhosttyFormatter = std::ptr::null_mut();
        unsafe {
            let result = sys::ghostty_formatter_terminal_new(
                std::ptr::null(),
                &mut formatter,
                self.terminal.as_ptr(),
            );
            if result != sys::SUCCESS {
                if !formatter.is_null() {
                    sys::ghostty_formatter_free(formatter);
                }
                return None;
            }
            if formatter.is_null() {
                return None;
            }
        }
        let result = self.format_selection(formatter, &selection);
        unsafe {
            sys::ghostty_formatter_free(formatter);
        }
        result
    }

    fn grid_ref_at(&self, row: usize, col: usize, history: usize) -> Option<sys::GridRef> {
        let (tag, y) = if row < history {
            (sys::POINT_TAG_HISTORY, row as u32)
        } else {
            (sys::POINT_TAG_ACTIVE, (row - history) as u32)
        };
        let point = sys::Point {
            tag,
            value: sys::PointValue {
                coordinate: sys::PointCoordinate { x: col as u16, y },
            },
        };
        let mut grid_ref = sys::GridRef::default();
        let result =
            unsafe { sys::ghostty_terminal_grid_ref(self.terminal.as_ptr(), point, &mut grid_ref) };
        (result == sys::SUCCESS && !grid_ref.node.is_null()).then_some(grid_ref)
    }

    fn format_selection(
        &self,
        formatter: sys::GhosttyFormatter,
        selection: &sys::Selection,
    ) -> Option<String> {
        let emit = sys::formatter::FORMAT_PLAIN;
        let unwrap = true;
        let trim = true;
        let mut out_ptr: *mut u8 = std::ptr::null_mut();
        let mut out_len = 0usize;
        let ok = unsafe {
            sys::ghostty_formatter_set(
                formatter,
                sys::formatter::OPT_EMIT,
                &emit as *const i32 as *const c_void,
            ) == sys::SUCCESS
                && sys::ghostty_formatter_set(
                    formatter,
                    sys::formatter::OPT_UNWRAP,
                    &unwrap as *const bool as *const c_void,
                ) == sys::SUCCESS
                && sys::ghostty_formatter_set(
                    formatter,
                    sys::formatter::OPT_TRIM,
                    &trim as *const bool as *const c_void,
                ) == sys::SUCCESS
                && sys::ghostty_formatter_set(
                    formatter,
                    sys::formatter::OPT_SELECTION,
                    selection as *const sys::Selection as *const c_void,
                ) == sys::SUCCESS
                && sys::ghostty_formatter_format_alloc(
                    formatter,
                    std::ptr::null(),
                    &mut out_ptr,
                    &mut out_len,
                ) == sys::SUCCESS
        };
        if !ok {
            if !out_ptr.is_null() {
                unsafe { sys::ghostty_free(std::ptr::null(), out_ptr, out_len) };
            }
            return None;
        }
        let text = if out_ptr.is_null() || out_len == 0 {
            String::new()
        } else {
            let bytes = unsafe { std::slice::from_raw_parts(out_ptr, out_len) };
            String::from_utf8_lossy(bytes).into_owned()
        };
        if !out_ptr.is_null() {
            unsafe { sys::ghostty_free(std::ptr::null(), out_ptr, out_len) };
        }
        (!text.is_empty()).then_some(text)
    }

    /// Full scrollback as plain text. Used by tests, search and diagnostics.
    pub fn dump(&self) -> String {
        let (history, offset) = self.scroll_metrics();
        let mut restore = None;
        if offset != 0 {
            let mut bar = sys::Scrollbar::default();
            unsafe {
                sys::ghostty_terminal_get(
                    self.terminal.as_ptr(),
                    sys::data::SCROLLBAR,
                    &mut bar as *mut sys::Scrollbar as *mut c_void,
                );
                let value = sys::ScrollViewport {
                    tag: sys::SCROLL_BOTTOM,
                    value: sys::ScrollValue { padding: [0; 2] },
                };
                sys::ghostty_terminal_scroll_viewport(self.terminal.as_ptr(), value);
            }
            restore = Some(bar.offset);
        }

        let mut lines: Vec<String> = Vec::with_capacity(history + self.rows as usize);
        for row in 0..history {
            lines.push(self.text_row_at(sys::POINT_TAG_HISTORY, row));
        }
        let mut screen = Vec::new();
        self.read_viewport_text(&mut screen);
        lines.extend(screen);

        if let Some(row) = restore {
            let value = sys::ScrollViewport {
                tag: sys::SCROLL_ROW,
                value: sys::ScrollValue { row: row as usize },
            };
            unsafe {
                sys::ghostty_terminal_scroll_viewport(self.terminal.as_ptr(), value);
            }
        }

        while lines.last().is_some_and(|line| line.is_empty()) {
            lines.pop();
        }
        lines.join("\n")
    }

    /// Text of one absolute grid row (`POINT_TAG_HISTORY`), spacers skipped.
    fn text_row_at(&self, tag: i32, row: usize) -> String {
        let mut text = String::with_capacity(self.cols as usize);
        for column in 0..self.cols {
            let point = sys::Point {
                tag,
                value: sys::PointValue {
                    coordinate: sys::PointCoordinate {
                        x: column,
                        y: row as u32,
                    },
                },
            };
            let mut grid_ref = sys::GridRef::default();
            unsafe {
                let result =
                    sys::ghostty_terminal_grid_ref(self.terminal.as_ptr(), point, &mut grid_ref);
                if result != sys::SUCCESS {
                    continue;
                }
                let mut packed: sys::GhosttyCell = 0;
                sys::ghostty_grid_ref_cell(&grid_ref, &mut packed);
                let mut wide = sys::CELL_WIDE_NARROW;
                sys::ghostty_cell_get(
                    packed,
                    sys::packed_data::WIDE,
                    &mut wide as *mut i32 as *mut c_void,
                );
                if matches!(
                    wide,
                    sys::CELL_WIDE_SPACER_TAIL | sys::CELL_WIDE_SPACER_HEAD
                ) {
                    continue;
                }
                let mut codepoints = [0u32; 16];
                let mut written = 0usize;
                let result = sys::ghostty_grid_ref_graphemes(
                    &grid_ref,
                    codepoints.as_mut_ptr(),
                    codepoints.len(),
                    &mut written,
                );
                if result != sys::SUCCESS || written == 0 {
                    text.push(' ');
                    continue;
                }
                for codepoint in &codepoints[..written.min(codepoints.len())] {
                    if let Some(ch) = char::from_u32(*codepoint) {
                        text.push(ch);
                    }
                }
            }
        }
        let trimmed = text.trim_end().len();
        text.truncate(trimmed);
        text
    }

    /// Case-insensitive search across scrollback and the live screen.
    ///
    /// Matching is delegated to the kernel's incremental search, which folds
    /// ASCII case only. A query containing non-ASCII letters is therefore run
    /// in a few case variants and the results are merged, so `école` still
    /// finds `École`; mixed-case non-ASCII words (`éCOLE`) only match a
    /// variant.
    pub fn search(&mut self, query: &str, limit: usize) -> Vec<SearchMatch> {
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let search = match self.search_handle() {
            Some(search) => search,
            None => return Vec::new(),
        };
        let (history, _) = self.scroll_metrics();
        let mut matches: Vec<SearchMatch> = Vec::new();
        let mut seen: HashSet<(i32, usize, i32, usize)> = HashSet::new();
        for needle in search_variants(query) {
            for hit in self.search_needle(search, &needle, history, limit) {
                if seen.insert((hit.line, hit.start_col, hit.end_line, hit.end_col)) {
                    matches.push(hit);
                }
            }
        }
        // The kernel reports newest first; the UI expects oldest first.
        matches.sort_by_key(|hit| (hit.line, hit.start_col, hit.end_line, hit.end_col));
        matches.truncate(limit);
        matches
    }

    /// One kernel search pass; results carry the end row too, so a match that
    /// spans a soft-wrapped boundary can be highlighted in full.
    ///
    /// The kernel lists matches newest first and has no output limit, so only
    /// the oldest `limit` entries are mapped: they are the ones the UI keeps,
    /// and a one-letter query over a huge scrollback must not allocate a
    /// `SearchMatch` for every hit.
    fn search_needle(
        &self,
        search: NonNull<c_void>,
        needle: &str,
        history: usize,
        limit: usize,
    ) -> Vec<SearchMatch> {
        let needle = sys::StringRef {
            ptr: needle.as_ptr(),
            len: needle.len(),
        };
        let scroll = sys::search::SCROLL_NONE;
        unsafe {
            let result = sys::ghostty_search_set(
                search.as_ptr(),
                sys::search::OPT_NEEDLE,
                &needle as *const sys::StringRef as *const c_void,
            );
            if result != sys::SUCCESS {
                return Vec::new();
            }
            sys::ghostty_search_set(
                search.as_ptr(),
                sys::search::OPT_SELECT_SCROLL,
                &scroll as *const i32 as *const c_void,
            );
            if sys::ghostty_search_run(search.as_ptr()) != sys::SUCCESS {
                return Vec::new();
            }
            let mut status = 0i32;
            for _ in 0..10_000 {
                if sys::ghostty_search_tick(search.as_ptr(), &mut status) != sys::SUCCESS {
                    break;
                }
                if status == sys::search::STATUS_COMPLETE {
                    break;
                }
            }

            let mut buffer = sys::SelectionBuffer {
                ptr: std::ptr::null_mut(),
                cap: 0,
                len: 0,
            };
            let result = sys::ghostty_search_get(
                search.as_ptr(),
                sys::search::DATA_MATCHES,
                &mut buffer as *mut sys::SelectionBuffer as *mut c_void,
            );
            if result != sys::SUCCESS && result != sys::OUT_OF_SPACE {
                return Vec::new();
            }
            if buffer.len == 0 {
                return Vec::new();
            }
            let count = buffer.len;
            let mut selections = vec![sys::Selection::default(); count];
            buffer.ptr = selections.as_mut_ptr();
            buffer.cap = count;
            let result = sys::ghostty_search_get(
                search.as_ptr(),
                sys::search::DATA_MATCHES,
                &mut buffer as *mut sys::SelectionBuffer as *mut c_void,
            );
            if result != sys::SUCCESS {
                return Vec::new();
            }
            let available = buffer.len.min(count);
            let first = available.saturating_sub(limit);
            selections[first..available]
                .iter()
                .filter_map(|selection| {
                    let start = self.selection_point(&selection.start, history)?;
                    let end = self
                        .selection_point(&selection.end, history)
                        .unwrap_or(start);
                    Some(SearchMatch {
                        line: start.0,
                        start_col: start.1,
                        end_line: end.0,
                        end_col: end.1,
                    })
                })
                .collect()
        }
    }

    fn selection_point(&self, grid_ref: &sys::GridRef, history: usize) -> Option<(i32, usize)> {
        let mut point = sys::PointCoordinate { x: 0, y: 0 };
        let result = unsafe {
            sys::ghostty_terminal_point_from_grid_ref(
                self.terminal.as_ptr(),
                grid_ref,
                sys::POINT_TAG_HISTORY,
                &mut point,
            )
        };
        if result != sys::SUCCESS {
            return None;
        }
        Some((point.y as i32 - history as i32, point.x as usize))
    }

    fn search_handle(&mut self) -> Option<NonNull<c_void>> {
        if let Some(search) = self.search {
            return Some(search);
        }
        let mut search: sys::GhosttySearch = std::ptr::null_mut();
        let result = unsafe {
            sys::ghostty_search_new(std::ptr::null(), &mut search, self.terminal.as_ptr())
        };
        if result != sys::SUCCESS {
            return None;
        }
        let search = NonNull::new(search)?;
        self.search = Some(search);
        Some(search)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe {
            if let Some(search) = self.search.take() {
                sys::ghostty_search_free(search.as_ptr());
            }
            sys::ghostty_render_state_row_cells_free(self.row_cells.as_ptr());
            sys::ghostty_render_state_row_iterator_free(self.row_iterator.as_ptr());
            sys::ghostty_render_state_free(self.render_state.as_ptr());
            sys::ghostty_terminal_free(self.terminal.as_ptr());
        }
    }
}

/// Resolve one cell's style against the pushed palette.
///
/// Ghostty reports the raw SGR intent (palette index, RGB, or none) plus
/// attribute flags. The resolved `fg`/`bg` brighten ANSI 0-7 for bold, dim for
/// faint, swap for inverse, and paint the background for hidden.
struct ResolvedStyle {
    fg: Rgb,
    bg: Rgb,
    bg_default: bool,
    fg_cached: bool,
    bg_cached: bool,
    style: Style,
}

/// Whether an SGR colour is fixed across palette/theme changes: truecolour or
/// one of the 256-colour table entries (indices 16-255). Defaults and ANSI
/// 0-15 resolve from the active terminal palette and already follow a theme
/// switch when the frame is rebuilt.
fn style_color_is_cached(colour: &sys::StyleColor) -> bool {
    match colour.tag {
        sys::STYLE_COLOR_RGB => true,
        sys::STYLE_COLOR_PALETTE => colour.value[0] >= 16,
        _ => false,
    }
}

fn resolve_style(
    style: &sys::Style,
    palette: &Palette,
    black_background_is_default: bool,
) -> ResolvedStyle {
    let bold = style.flags & sys::STYLE_FLAG_BOLD != 0;
    let mut fg = resolve_color(&style.fg_color, palette, bold, palette.foreground);
    let mut bg = resolve_color(&style.bg_color, palette, false, palette.background);
    let mut fg_cached = style_color_is_cached(&style.fg_color);
    let mut bg_cached = style_color_is_cached(&style.bg_color);
    // An explicit black counts as "no background" when the host renders the
    // console's legacy default that way (see
    // `TerminalOptions::black_background_is_default`).
    let explicit_black = black_background_is_default
        && style.bg_color.tag == sys::STYLE_COLOR_PALETTE
        && style.bg_color.value[0] == 0;
    let bg_default = (style.bg_color.tag == sys::STYLE_COLOR_NONE || explicit_black)
        && style.flags & sys::STYLE_FLAG_INVERSE == 0;

    if style.flags & sys::STYLE_FLAG_FAINT != 0 {
        fg = fg.mix(palette.background, 0.35);
    }
    if style.flags & sys::STYLE_FLAG_INVERSE != 0 {
        std::mem::swap(&mut fg, &mut bg);
        std::mem::swap(&mut fg_cached, &mut bg_cached);
    }
    if style.flags & sys::STYLE_FLAG_INVISIBLE != 0 {
        fg = bg;
        fg_cached = bg_cached;
    }

    let underline = (style.flags & sys::STYLE_UNDERLINE_MASK) != 0;
    let underline_color = match style.underline_color.tag {
        sys::STYLE_COLOR_RGB => Some(Rgb::new(
            style.underline_color.value[0],
            style.underline_color.value[1],
            style.underline_color.value[2],
        )),
        sys::STYLE_COLOR_PALETTE => Some(palette.indexed(style.underline_color.value[0])),
        _ => None,
    };
    let out = Style {
        bold,
        italic: style.flags & sys::STYLE_FLAG_ITALIC != 0,
        underline,
        underline_color,
        underline_color_cached: style_color_is_cached(&style.underline_color),
        strikeout: style.flags & sys::STYLE_FLAG_STRIKETHROUGH != 0,
    };
    ResolvedStyle {
        fg,
        bg,
        bg_default,
        fg_cached,
        bg_cached,
        style: out,
    }
}

/// A terminal background is the authoritative light/dark signal a TUI sees.
/// Use relative luminance so saturated dark colours are not mistaken for light
/// merely because one channel is high.
fn color_scheme_for(background: Rgb) -> i32 {
    let channel = |value: u8| {
        let value = value as f32 / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance = 0.2126 * channel(background.r)
        + 0.7152 * channel(background.g)
        + 0.0722 * channel(background.b);
    if luminance < 0.5 {
        sys::COLOR_SCHEME_DARK
    } else {
        sys::COLOR_SCHEME_LIGHT
    }
}

fn resolve_color(color: &sys::StyleColor, palette: &Palette, bold: bool, default: Rgb) -> Rgb {
    match color.tag {
        sys::STYLE_COLOR_RGB => Rgb::new(color.value[0], color.value[1], color.value[2]),
        sys::STYLE_COLOR_PALETTE => {
            let mut index = color.value[0];
            if bold && index < 8 {
                index += 8;
            }
            palette.indexed(index)
        }
        _ => {
            if bold {
                palette.bright_foreground
            } else {
                default
            }
        }
    }
}

/// Case variants to feed the kernel's ASCII-only matcher.
///
/// A plain ASCII query is searched once. A query with non-ASCII letters is
/// tried as typed, lowercased, uppercased and title-cased; the caller merges
/// and de-duplicates the results. This covers the ordinary forms (`école` in
/// `École`, `ÉCOLE` in `école`) without inventing a second text grid.
fn search_variants(query: &str) -> Vec<String> {
    let mut variants = vec![query.to_string()];
    if query.chars().any(|ch| !ch.is_ascii() && ch.is_alphabetic()) {
        for variant in [
            query.to_lowercase(),
            query.to_uppercase(),
            title_case(query),
        ] {
            if !variant.is_empty() && !variants.contains(&variant) {
                variants.push(variant);
            }
        }
    }
    variants
}

fn title_case(query: &str) -> String {
    let mut chars = query.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    first.to_uppercase().chain(chars).collect()
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
mod selection_text_tests {
    use super::*;

    #[test]
    fn selection_text_includes_scrollback_rows_outside_the_viewport() {
        let mut term = Terminal::new(12, 4, 100);
        for line in 1..=20 {
            if line > 1 {
                term.feed(b"\r\n");
            }
            term.feed(format!("line {line}").as_bytes());
        }
        let frame = term.frame();
        assert!(
            frame.history_size >= 16,
            "the selection must cross scrollback"
        );
        assert_eq!(term.total_rows(), 20);

        let range = GridRange {
            start: (0, 0),
            end: (19, 7),
        };
        let text = term.text_in_range(range).expect("selection text");
        assert_eq!(text.lines().count(), 20);
        assert!(text.starts_with("line 1\nline 2\n"));
        assert!(text.ends_with("\nline 20"));

        // Scrollback-stable rows do not depend on the viewport scroll offset.
        term.scroll(5);
        assert_eq!(term.text_in_range(range).as_deref(), Some(text.as_str()));
    }

    #[test]
    fn selection_text_matches_unwrapped_and_trimmed_viewport_copy() {
        let mut term = Terminal::new(10, 4, 100);
        term.feed(b"abcdefghijklmno\r\nnext");
        let range = GridRange {
            start: (0, 0),
            end: (2, 3),
        };
        assert_eq!(
            term.text_in_range(range).as_deref(),
            Some("abcdefghijklmno\nnext")
        );
    }

    #[test]
    fn selection_text_can_start_before_the_live_viewport() {
        let mut term = Terminal::new(12, 4, 100);
        for line in 1..=20 {
            if line > 1 {
                term.feed(b"\r\n");
            }
            term.feed(format!("line {line}").as_bytes());
        }
        let partial = GridRange {
            start: (17, 5),
            end: (19, 6),
        };
        assert_eq!(
            term.text_in_range(partial).as_deref(),
            Some("18\nline 19\nline 20")
        );
    }
}
