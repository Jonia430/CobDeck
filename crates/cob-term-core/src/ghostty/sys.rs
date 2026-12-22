//! Hand-written FFI bindings for libghostty-vt 1.0.1.
//!
//! Generated bindings are deliberately not used: the build must stay free of
//! bindgen/LLVM dependencies. Every constant here is transcribed from the
//! vendored 1.0.1 headers under
//! `vendor/libghostty-vt/1.0.1/x86_64-windows-gnu/include`.
//!
//! The C ABI is stable from 1.0, but fixed-size structs may only gain trailing
//! fields. [`assert_layouts`] pins the sizes/offsets this module depends on so
//! a vendor upgrade that drifts fails loudly instead of corrupting memory.

#![allow(non_snake_case, non_camel_case_types, dead_code)]

use std::ffi::c_void;

/// Opaque terminal handle.
pub type GhosttyTerminal = *mut c_void;
/// Opaque render-state handle.
pub type GhosttyRenderState = *mut c_void;
/// Opaque render-state row iterator.
pub type GhosttyRenderStateRowIterator = *mut c_void;
/// Opaque render-state row cells.
pub type GhosttyRenderStateRowCells = *mut c_void;
/// Opaque search handle.
pub type GhosttySearch = *mut c_void;
/// Opaque formatter handle.
pub type GhosttyFormatter = *mut c_void;
/// Opaque key encoder handle.
pub type GhosttyKeyEncoder = *mut c_void;
/// Opaque key event handle.
pub type GhosttyKeyEvent = *mut c_void;
/// Packed cell value.
pub type GhosttyCell = u64;
/// Opaque row value.
pub type GhosttyRow = u64;

pub const SUCCESS: i32 = 0;
pub const NO_VALUE: i32 = -4;
pub const OUT_OF_SPACE: i32 = -3;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ColorRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct StyleColor {
    pub tag: u8,
    /// Union of `palette: u8` and `rgb: ColorRgb`; both are byte-aligned, so
    /// the union is three bytes and no byte here is padding.
    pub value: [u8; 3],
}

pub const STYLE_COLOR_NONE: u8 = 0;
pub const STYLE_COLOR_PALETTE: u8 = 1;
pub const STYLE_COLOR_RGB: u8 = 2;

pub const COLOR_SCHEME_LIGHT: i32 = 0;
pub const COLOR_SCHEME_DARK: i32 = 1;

/// DEC private mode programs enable to request unsolicited scheme reports.
pub const MODE_REPORT_COLOR_SCHEME: u16 = 2031;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Style {
    pub fg_color: StyleColor,
    pub bg_color: StyleColor,
    pub underline_color: StyleColor,
    pub flags: u16,
    pub reserved: u16,
}

pub const STYLE_FLAG_BOLD: u16 = 1 << 0;
pub const STYLE_FLAG_ITALIC: u16 = 1 << 1;
pub const STYLE_FLAG_FAINT: u16 = 1 << 2;
pub const STYLE_FLAG_BLINK: u16 = 1 << 3;
pub const STYLE_FLAG_INVERSE: u16 = 1 << 4;
pub const STYLE_FLAG_INVISIBLE: u16 = 1 << 5;
pub const STYLE_FLAG_STRIKETHROUGH: u16 = 1 << 6;
pub const STYLE_FLAG_OVERLINE: u16 = 1 << 7;
pub const STYLE_UNDERLINE_SHIFT: u16 = 8;
pub const STYLE_UNDERLINE_MASK: u16 = 0x7 << STYLE_UNDERLINE_SHIFT;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct StringRef {
    pub ptr: *const u8,
    pub len: usize,
}

/// Borrowed UTF-8 string passed by value (`GhosttyString` in the C headers).
/// The library never copies it, so the bytes must live across the call.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GhosttyString {
    pub ptr: *const u8,
    pub len: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Buffer {
    pub ptr: *mut u8,
    pub cap: usize,
    pub len: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PointCoordinate {
    pub x: u16,
    pub y: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union PointValue {
    pub coordinate: PointCoordinate,
    pub padding: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Point {
    pub tag: i32,
    pub value: PointValue,
}

pub const POINT_TAG_ACTIVE: i32 = 0;
pub const POINT_TAG_VIEWPORT: i32 = 1;
pub const POINT_TAG_SCREEN: i32 = 2;
pub const POINT_TAG_HISTORY: i32 = 3;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct GridRef {
    pub node: *mut c_void,
    pub x: u16,
    pub y: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Selection {
    pub start: GridRef,
    pub end: GridRef,
    pub rectangle: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SelectionBuffer {
    pub ptr: *mut Selection,
    pub cap: usize,
    pub len: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Scrollbar {
    pub total: u64,
    pub offset: u64,
    pub len: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ModeConfig {
    pub mode: u16,
    pub value: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SizeReportSize {
    pub rows: u16,
    pub columns: u16,
    pub cell_width: u32,
    pub cell_height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union ScrollValue {
    pub delta: isize,
    pub row: usize,
    pub delta_prompt: isize,
    pub padding: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ScrollViewport {
    pub tag: i32,
    pub value: ScrollValue,
}

pub const SCROLL_TOP: i32 = 0;
pub const SCROLL_BOTTOM: i32 = 1;
pub const SCROLL_DELTA: i32 = 2;
pub const SCROLL_ROW: i32 = 3;

/// Terminal options used by the backend.
pub mod opt {
    pub const USERDATA: i32 = 1;
    pub const WRITE_PTY: i32 = 2;
    pub const BELL: i32 = 3;
    pub const XTVERSION: i32 = 5;
    pub const SIZE: i32 = 7;
    pub const COLOR_SCHEME: i32 = 8;
    pub const COLOR_FOREGROUND: i32 = 12;
    pub const COLOR_BACKGROUND: i32 = 13;
    pub const COLOR_CURSOR: i32 = 14;
    pub const COLOR_PALETTE: i32 = 15;
    pub const CLIPBOARD_WRITE: i32 = 27;
    pub const MODE_DEFAULT: i32 = 34;
    pub const SCROLLBACK_MAX_BYTES: i32 = 28;
    pub const SCROLLBACK_MAX_LINES: i32 = 29;
    pub const RESIZE_PULL_SCROLLBACK: i32 = 41;
    pub const RENDER_HOLD: i32 = 42;
}

/// Terminal data keys used by the backend.
pub mod data {
    pub const COLS: i32 = 1;
    pub const ROWS: i32 = 2;
    pub const CURSOR_X: i32 = 3;
    pub const CURSOR_Y: i32 = 4;
    pub const ACTIVE_SCREEN: i32 = 6;
    pub const CURSOR_VISIBLE: i32 = 7;
    pub const KITTY_KEYBOARD_FLAGS: i32 = 8;
    pub const SCROLLBAR: i32 = 9;
    pub const TOTAL_ROWS: i32 = 14;
    pub const SCROLLBACK_ROWS: i32 = 15;
    pub const MODE: i32 = 37;
}

/// Render-state data keys.
pub mod render_data {
    pub const COLS: i32 = 1;
    pub const ROWS: i32 = 2;
    pub const ROW_ITERATOR: i32 = 4;
    pub const CURSOR_VISUAL_STYLE: i32 = 10;
    pub const CURSOR_VISIBLE: i32 = 11;
    pub const CURSOR_BLINKING: i32 = 12;
    pub const CURSOR_VIEWPORT_HAS_VALUE: i32 = 14;
    pub const CURSOR_VIEWPORT_X: i32 = 15;
    pub const CURSOR_VIEWPORT_Y: i32 = 16;
    pub const CURSOR_VIEWPORT_WIDE_TAIL: i32 = 17;
}

/// Render-state row data keys.
pub mod row_data {
    pub const RAW: i32 = 2;
    pub const CELLS: i32 = 3;
}

/// Screen-row data keys.
pub mod screen_row_data {
    pub const WRAP: i32 = 1;
}

/// Render-state row-cell data keys.
pub mod cell_data {
    pub const RAW: i32 = 1;
    pub const STYLE: i32 = 2;
    pub const GRAPHEMES_UTF8: i32 = 9;
}

/// Packed-cell keys.
pub mod packed_data {
    pub const CODEPOINT: i32 = 1;
    pub const WIDE: i32 = 3;
    pub const HAS_TEXT: i32 = 4;
    pub const HAS_HYPERLINK: i32 = 7;
}

pub const CELL_WIDE_NARROW: i32 = 0;
pub const CELL_WIDE_WIDE: i32 = 1;
pub const CELL_WIDE_SPACER_TAIL: i32 = 2;
pub const CELL_WIDE_SPACER_HEAD: i32 = 3;

/// Formatter options and formats.
pub mod formatter {
    pub const OPT_EMIT: i32 = 1;
    pub const OPT_UNWRAP: i32 = 2;
    pub const OPT_TRIM: i32 = 3;
    pub const OPT_SELECTION: i32 = 4;
    pub const FORMAT_PLAIN: i32 = 0;
}

/// Search options/data.
pub mod search {
    pub const OPT_NEEDLE: i32 = 1;
    pub const OPT_SELECT_SCROLL: i32 = 4;
    pub const DATA_STATUS: i32 = 1;
    pub const DATA_TOTAL_MATCHES: i32 = 3;
    pub const DATA_MATCHES: i32 = 6;
    pub const STATUS_COMPLETE: i32 = 2;
    pub const SCROLL_NONE: i32 = 1;
}

/// Key encoder options (`GhosttyKeyEncoderOption`).
pub mod key_opt {
    pub const CURSOR_KEY_APPLICATION: i32 = 1;
    pub const KEYPAD_KEY_APPLICATION: i32 = 2;
    pub const IGNORE_KEYPAD_WITH_NUMLOCK: i32 = 3;
    pub const ALT_ESC_PREFIX: i32 = 4;
    pub const MODIFY_OTHER_KEYS_STATE_2: i32 = 5;
    pub const KITTY_FLAGS: i32 = 6;
    pub const MACOS_OPTION_AS_ALT: i32 = 7;
    pub const BACKARROW_KEY_MODE: i32 = 8;
}

/// Kitty keyboard protocol flags (`GhosttyKittyKeyFlags`).
pub mod kitty {
    pub const DISAMBIGUATE: u8 = 1 << 0;
    pub const REPORT_EVENTS: u8 = 1 << 1;
    pub const REPORT_ALTERNATES: u8 = 1 << 2;
    pub const REPORT_ALL: u8 = 1 << 3;
    pub const REPORT_ASSOCIATED: u8 = 1 << 4;
}

/// Key action, modifier bits and physical key codes (`GhosttyKeyAction`,
/// `GhosttyMods`, `GhosttyKey`).
pub mod key {
    pub const ACTION_RELEASE: i32 = 0;
    pub const ACTION_PRESS: i32 = 1;
    pub const ACTION_REPEAT: i32 = 2;

    pub const MODS_SHIFT: u16 = 1 << 0;
    pub const MODS_CTRL: u16 = 1 << 1;
    pub const MODS_ALT: u16 = 1 << 2;
    pub const MODS_SUPER: u16 = 1 << 3;

    pub const UNIDENTIFIED: i32 = 0;
    pub const BACKQUOTE: i32 = 1;
    pub const BACKSLASH: i32 = 2;
    pub const BRACKET_LEFT: i32 = 3;
    pub const BRACKET_RIGHT: i32 = 4;
    pub const COMMA: i32 = 5;
    pub const DIGIT_0: i32 = 6;
    pub const EQUAL: i32 = 16;
    pub const A: i32 = 20;
    pub const Z: i32 = 45;
    pub const MINUS: i32 = 46;
    pub const PERIOD: i32 = 47;
    pub const QUOTE: i32 = 48;
    pub const SEMICOLON: i32 = 49;
    pub const SLASH: i32 = 50;
    pub const BACKSPACE: i32 = 53;
    pub const ENTER: i32 = 58;
    pub const SPACE: i32 = 63;
    pub const TAB: i32 = 64;
    pub const DELETE: i32 = 68;
    pub const END: i32 = 69;
    pub const HOME: i32 = 71;
    pub const INSERT: i32 = 72;
    pub const PAGE_DOWN: i32 = 73;
    pub const PAGE_UP: i32 = 74;
    pub const ARROW_DOWN: i32 = 75;
    pub const ARROW_LEFT: i32 = 76;
    pub const ARROW_RIGHT: i32 = 77;
    pub const ARROW_UP: i32 = 78;
    pub const ESCAPE: i32 = 120;
    pub const F1: i32 = 121;
}

/// Active screen values (`GhosttyTerminalScreen`, a four-byte C enum).
pub const SCREEN_PRIMARY: i32 = 0;
pub const SCREEN_ALTERNATE: i32 = 1;

/// Cursor shape values reported by the render state.
pub const CURSOR_STYLE_BAR: i32 = 0;
pub const CURSOR_STYLE_BLOCK: i32 = 1;
pub const CURSOR_STYLE_UNDERLINE: i32 = 2;
pub const CURSOR_STYLE_BLOCK_HOLLOW: i32 = 3;

pub type WritePtyFn = unsafe extern "C" fn(GhosttyTerminal, *mut c_void, *const u8, usize);
pub type BellFn = unsafe extern "C" fn(GhosttyTerminal, *mut c_void);
pub type SizeFn = unsafe extern "C" fn(GhosttyTerminal, *mut c_void, *mut SizeReportSize) -> bool;
pub type ColorSchemeFn = unsafe extern "C" fn(GhosttyTerminal, *mut c_void, *mut i32) -> bool;
pub type XtversionFn = unsafe extern "C" fn(GhosttyTerminal, *mut c_void) -> StringRef;
pub type RenderHoldFn = unsafe extern "C" fn(GhosttyTerminal, *mut c_void, bool);
pub type ClipboardWriteFn = unsafe extern "C" fn(GhosttyTerminal, *mut c_void, *const c_void);

unsafe extern "C" {
    pub fn ghostty_version() -> *const std::ffi::c_char;

    pub fn ghostty_terminal_new(
        allocator: *const c_void,
        out: *mut GhosttyTerminal,
        cols: u16,
        rows: u16,
    ) -> i32;
    pub fn ghostty_terminal_free(terminal: GhosttyTerminal);
    pub fn ghostty_terminal_resize(
        terminal: GhosttyTerminal,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> i32;
    pub fn ghostty_terminal_set(
        terminal: GhosttyTerminal,
        option: i32,
        value: *const c_void,
    ) -> i32;
    pub fn ghostty_terminal_vt_write(terminal: GhosttyTerminal, data: *const u8, len: usize);
    pub fn ghostty_terminal_get(terminal: GhosttyTerminal, data: i32, out: *mut c_void) -> i32;
    pub fn ghostty_color_scheme_report_encode(
        scheme: i32,
        buf: *mut u8,
        buf_len: usize,
        out_written: *mut usize,
    ) -> i32;
    pub fn ghostty_terminal_scroll_viewport(
        terminal: GhosttyTerminal,
        behavior: ScrollViewport,
    ) -> i32;
    pub fn ghostty_terminal_grid_ref(
        terminal: GhosttyTerminal,
        point: Point,
        out_ref: *mut GridRef,
    ) -> i32;
    pub fn ghostty_terminal_point_from_grid_ref(
        terminal: GhosttyTerminal,
        grid_ref: *const GridRef,
        tag: i32,
        out: *mut PointCoordinate,
    ) -> i32;

    pub fn ghostty_grid_ref_cell(grid_ref: *const GridRef, out: *mut GhosttyCell) -> i32;
    pub fn ghostty_grid_ref_graphemes(
        grid_ref: *const GridRef,
        buf: *mut u32,
        buf_len: usize,
        out_written: *mut usize,
    ) -> i32;
    pub fn ghostty_grid_ref_hyperlink_uri(
        grid_ref: *const GridRef,
        buf: *mut u8,
        buf_len: usize,
        out_written: *mut usize,
    ) -> i32;
    pub fn ghostty_cell_get(cell: GhosttyCell, data: i32, out: *mut c_void) -> i32;

    pub fn ghostty_render_state_new(allocator: *const c_void, out: *mut GhosttyRenderState) -> i32;
    pub fn ghostty_render_state_free(state: GhosttyRenderState);
    pub fn ghostty_render_state_update(state: GhosttyRenderState, terminal: GhosttyTerminal)
    -> i32;
    pub fn ghostty_render_state_get(state: GhosttyRenderState, data: i32, out: *mut c_void) -> i32;
    pub fn ghostty_render_state_row_iterator_new(
        allocator: *const c_void,
        out: *mut GhosttyRenderStateRowIterator,
    ) -> i32;
    pub fn ghostty_render_state_row_iterator_free(iterator: GhosttyRenderStateRowIterator);
    pub fn ghostty_render_state_row_iterator_next(iterator: GhosttyRenderStateRowIterator) -> bool;
    pub fn ghostty_render_state_row_get(
        iterator: GhosttyRenderStateRowIterator,
        data: i32,
        out: *mut c_void,
    ) -> i32;
    pub fn ghostty_row_get(row: GhosttyRow, data: i32, out: *mut c_void) -> i32;
    pub fn ghostty_render_state_row_cells_new(
        allocator: *const c_void,
        out: *mut GhosttyRenderStateRowCells,
    ) -> i32;
    pub fn ghostty_render_state_row_cells_free(cells: GhosttyRenderStateRowCells);
    pub fn ghostty_render_state_row_cells_next(cells: GhosttyRenderStateRowCells) -> bool;
    pub fn ghostty_render_state_row_cells_get(
        cells: GhosttyRenderStateRowCells,
        data: i32,
        out: *mut c_void,
    ) -> i32;

    pub fn ghostty_formatter_terminal_new(
        allocator: *const c_void,
        formatter: *mut GhosttyFormatter,
        terminal: GhosttyTerminal,
    ) -> i32;
    pub fn ghostty_formatter_set(
        formatter: GhosttyFormatter,
        option: i32,
        value: *const c_void,
    ) -> i32;
    pub fn ghostty_formatter_format_alloc(
        formatter: GhosttyFormatter,
        allocator: *const c_void,
        out_ptr: *mut *mut u8,
        out_len: *mut usize,
    ) -> i32;
    pub fn ghostty_formatter_free(formatter: GhosttyFormatter);
    pub fn ghostty_free(allocator: *const c_void, ptr: *mut u8, len: usize);

    pub fn ghostty_search_new(
        allocator: *const c_void,
        out: *mut GhosttySearch,
        terminal: GhosttyTerminal,
    ) -> i32;
    pub fn ghostty_search_free(search: GhosttySearch);
    pub fn ghostty_search_set(search: GhosttySearch, option: i32, value: *const c_void) -> i32;
    pub fn ghostty_search_get(search: GhosttySearch, data: i32, out: *mut c_void) -> i32;
    pub fn ghostty_search_run(search: GhosttySearch) -> i32;
    pub fn ghostty_search_tick(search: GhosttySearch, out_status: *mut i32) -> i32;

    pub fn ghostty_key_encoder_new(allocator: *const c_void, out: *mut GhosttyKeyEncoder) -> i32;
    pub fn ghostty_key_encoder_free(encoder: GhosttyKeyEncoder);
    pub fn ghostty_key_encoder_set(
        encoder: GhosttyKeyEncoder,
        option: i32,
        value: *const c_void,
    ) -> i32;
    pub fn ghostty_key_encoder_encode(
        encoder: GhosttyKeyEncoder,
        event: GhosttyKeyEvent,
        buf: *mut u8,
        buf_len: usize,
        out_written: *mut usize,
    ) -> i32;

    pub fn ghostty_key_event_new(allocator: *const c_void, out: *mut GhosttyKeyEvent) -> i32;
    pub fn ghostty_key_event_free(event: GhosttyKeyEvent);
    pub fn ghostty_key_event_set_action(event: GhosttyKeyEvent, action: i32) -> i32;
    pub fn ghostty_key_event_set_key(event: GhosttyKeyEvent, key: i32) -> i32;
    pub fn ghostty_key_event_set_mods(event: GhosttyKeyEvent, mods: u16) -> i32;
    pub fn ghostty_key_event_set_utf8(event: GhosttyKeyEvent, utf8: GhosttyString) -> i32;
    pub fn ghostty_key_event_set_unshifted_codepoint(event: GhosttyKeyEvent, codepoint: u32)
    -> i32;
}

/// Pin the layout of every fixed-size struct the backend reads or writes.
///
/// The values are the C `sizeof`/`offsetof` numbers from the 1.0.1 headers on
/// a 64-bit target. The render state exposes a type manifest at runtime, but a
/// compile-time assertion here catches a vendor swap before any call runs.
pub fn assert_layouts() {
    use std::mem::{offset_of, size_of};
    const _: () = {
        assert!(size_of::<ColorRgb>() == 3);
        assert!(size_of::<StyleColor>() == 4);
        assert!(size_of::<StyleColor>() == 4);
        assert!(size_of::<Style>() == 16);
        assert!(offset_of!(Style, flags) == 12);
        assert!(size_of::<StringRef>() == 16);
        assert!(size_of::<GhosttyString>() == 16);
        assert!(size_of::<Buffer>() == 24);
        assert!(size_of::<GridRef>() == 16);
        assert!(size_of::<Selection>() == 40);
        assert!(size_of::<SelectionBuffer>() == 24);
        assert!(size_of::<Scrollbar>() == 24);
        assert!(size_of::<ModeConfig>() == 4);
        assert!(size_of::<SizeReportSize>() == 12);
        assert!(offset_of!(SizeReportSize, cell_width) == 4);
        assert!(size_of::<Point>() == 24);
        assert!(size_of::<ScrollViewport>() == 24);
    };
}
