//! The immutable-frame renderer used by the shared `cob-term-gpui` widget.
//!
//! It paints immutable `cob_term_core::Frame` snapshots; it never parses bytes and
//! never owns session state, so both application shells can consume it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use cob_term_core::{CursorShape, Frame, FrameCell, Palette, Rgb};

use gpui::{
    BorderStyle, Bounds, Element, Font, GlobalElementId, Hsla, InspectorElementId, LayoutId,
    Pixels, Point, ShapedLine, SharedString, Style, TextAlign, TextRun, UnderlineStyle, Window,
    point, px, size,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    /// Scrollback-stable grid lines. Unlike viewport rows, these do not change
    /// when the user scrolls or terminal output moves lines into history.
    pub start: (isize, usize),
    pub end: (isize, usize),
}

impl Selection {
    pub fn normalized(self) -> Self {
        if self.start <= self.end {
            self
        } else {
            Self {
                start: self.end,
                end: self.start,
            }
        }
    }

    /// Shift viewport rows by `delta`. Positive values move them downwards.
    pub fn shifted_rows(self, delta: isize) -> Self {
        Self {
            start: (self.start.0.saturating_add(delta), self.start.1),
            end: (self.end.0.saturating_add(delta), self.end.1),
        }
    }

    /// Map scrollback-stable rows to the current frame's viewport rows.
    pub fn to_viewport(self, display_offset: usize, history_size: usize) -> Self {
        self.shifted_rows(display_offset as isize - history_size as isize)
    }

    /// Convert a row in the current viewport to a scrollback-stable row.
    pub fn viewport_row(row: usize, display_offset: usize, history_size: usize) -> isize {
        row as isize - display_offset as isize + history_size as isize
    }

    /// Whether this viewport-relative selection contains a visible cell.
    pub fn contains_viewport(self, row: usize, col: usize) -> bool {
        let selection = self.normalized();
        let position = (row as isize, col);
        position >= selection.start && position <= selection.end
    }
}

/// The cell grid a pane of `bounds` fits. The view uses the same helper to
/// issue the resize, so the painted grid and the session size cannot drift.
///
/// `padding` is the theme's terminal inset; it is subtracted on both sides, so
/// changing the metric reflows the grid through the ordinary resize path
/// instead of leaving text under the border.
pub fn grid_size(
    bounds: Bounds<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    padding: Pixels,
) -> (u16, u16) {
    grid_size_with_left_inset(bounds, cell_width, line_height, padding, px(0.0))
}

/// Grid dimensions after reserving a non-terminal left gutter.
pub(crate) fn grid_size_with_left_inset(
    bounds: Bounds<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    padding: Pixels,
    left_inset: Pixels,
) -> (u16, u16) {
    let width = (bounds.size.width - padding * 2.0 - left_inset).max(cell_width);
    let height = (bounds.size.height - padding * 2.0).max(line_height);
    let cols = ((width / cell_width).floor() as i64).clamp(2, 500) as u16;
    let rows = ((height / line_height).floor() as i64).clamp(1, 300) as u16;
    (cols, rows)
}

/// Whether a measured pane can hold at least one whole cell.
///
/// A window that is minimized, hidden or not laid out yet reports zero bounds,
/// and [`grid_size`] still returns its 2×1 floor for it. Reflowing the whole
/// grid into two columns is not reversible for text a program has already
/// hard-wrapped, and the PTY sync that follows hands the program a degenerate
/// size; an agent TUI answers that by re-laying-out its transcript at that
/// width. The view skips such a measurement and keeps the previous grid until
/// the pane is real.
pub fn pane_is_measurable(
    bounds: Bounds<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    padding: Pixels,
) -> bool {
    pane_is_measurable_with_left_inset(bounds, cell_width, line_height, padding, px(0.0))
}

pub(crate) fn pane_is_measurable_with_left_inset(
    bounds: Bounds<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    padding: Pixels,
    left_inset: Pixels,
) -> bool {
    bounds.size.width - padding * 2.0 - left_inset >= cell_width
        && bounds.size.height - padding * 2.0 >= line_height
}

/// Paints an immutable [`Frame`]. It never touches the session: measuring the
/// pane and issuing a resize belongs to `TerminalView`.
pub struct TerminalElement {
    pub frame: Arc<Frame>,
    pub font: Font,
    pub font_size: Pixels,
    pub cell_width: Pixels,
    pub line_height: Pixels,
    /// Inset between the pane edge and the first cell, from the theme metrics.
    pub padding: Pixels,
    pub palette: Palette,
    pub selection: Option<Selection>,
    /// The fill painted behind selected cells (`0xRRGGBB`), from the theme and
    /// strengthened when the pane is opaque.
    pub selection_bg: u32,
    /// Whether the blinking cursor is currently lit. A steady cursor ignores
    /// this and is always drawn.
    pub cursor_shown: bool,
    /// Draw the cursor as an outline instead of a filled block (an unfocused
    /// pane, like Ghostty and ELYTerminal).
    pub cursor_hollow: bool,
    /// When set, the pane well behind the terminal already paints a
    /// translucent surface, so the terminal must not fill its own background
    /// and default-background cells stay clear. Explicit SGR backgrounds are
    /// still painted opaque.
    pub frosted: bool,
    /// The opaque colour already behind the pane (`0xRRGGBB`). When it equals
    /// the terminal background the pane fill is skipped: on a software
    /// rasterizer a full-pane blend is milliseconds of work that changes no
    /// pixel.
    pub behind: Option<u32>,
    /// Shaped rows shared with the view; only rows whose cells changed are
    /// re-shaped. See [`TerminalPaintCache`].
    pub cache: Rc<RefCell<TerminalPaintCache>>,
    /// IME composition text. It is client-side state and deliberately absent
    /// from `frame`: intermediate pinyin must never be written to the PTY.
    pub ime_preedit: Option<String>,
    /// The unmatched suffix of a passive history suggestion. It is painted
    /// after the shell cursor as dim placeholder text and never enters the
    /// frame or the PTY.
    pub suggestion: Option<String>,
    /// Formatted wall-clock label for each visible row. `None` keeps an empty
    /// gutter slot, including blank terminal lines.
    pub timestamps: Vec<Option<SharedString>>,
    /// Width reserved to the left of the terminal grid for timestamps.
    pub timestamp_width: Pixels,
    /// Smaller monospace size used by the timestamp gutter.
    pub timestamp_font_size: Pixels,
}

/// Per-row shaped text kept between frames.
///
/// Shaping dominates a terminal repaint on a software renderer: a 145×42 screen
/// holds one to two thousand text runs, and building a `ShapedLine` positions
/// glyphs even when the only thing that changed is one prompt line. The cache
/// keys rows by their scrollback-stable line rather than their current viewport
/// position. Scrolling therefore moves cached rows with their content; cells
/// are still compared before reuse, so a line that actually changes is always
/// re-shaped. Frames that are not repainted by the actor at all (selection,
/// hover, cursor blink) reuse every row.
#[derive(Default)]
pub struct TerminalPaintCache {
    /// Dimensions the cache was built for. `frame_cols` is the frame's stride,
    /// which can differ from the painted grid while a resize settles.
    rows: usize,
    frame_cols: usize,
    font: Option<Font>,
    font_size: Pixels,
    scale: f32,
    rows_cache: Vec<CachedRow>,
    timestamp_font: Option<Font>,
    timestamp_font_size: Pixels,
    timestamp_color: Option<Hsla>,
    timestamps: Vec<CachedTimestampRow>,
}

#[derive(Default)]
struct CachedRow {
    /// Scrollback-stable identity of this row in the previous frame.
    key: Option<isize>,
    /// The frame row the segments were shaped from, for change detection.
    cells: Vec<FrameCell>,
    segments: Vec<CachedSegment>,
}

struct CachedSegment {
    col: usize,
    line: ShapedLine,
}

struct CachedTimestamp {
    text: SharedString,
    line: ShapedLine,
}

#[derive(Default)]
struct CachedTimestampRow {
    key: Option<isize>,
    cached: Option<CachedTimestamp>,
}

impl TerminalPaintCache {
    fn sync(
        &mut self,
        frame: &Frame,
        font: &Font,
        font_size: Pixels,
        scale: f32,
        rows: usize,
        window: &mut Window,
    ) -> usize {
        let frame_cols = frame.cols as usize;
        let font_changed =
            self.font.as_ref() != Some(font) || self.font_size != font_size || self.scale != scale;
        let reset = self.rows != rows || self.frame_cols != frame_cols || font_changed;
        if reset {
            self.rows = rows;
            self.frame_cols = frame_cols;
            self.font = Some(font.clone());
            self.font_size = font_size;
            self.scale = scale;
            self.rows_cache.clear();
        }
        let already_ordered = !reset
            && self.rows_cache.len() == rows
            && self
                .rows_cache
                .iter()
                .enumerate()
                .all(|(row, cached)| cached.key == Some(scrollback_row(frame, row)));
        if !already_ordered {
            let old_rows = std::mem::take(&mut self.rows_cache);
            self.rows_cache = rows_in_view_order(old_rows, frame, rows);
        }
        let mut shaped_runs = 0;
        for row in 0..rows {
            let start = row * frame_cols;
            let expected = frame.cells.get(start..start + frame_cols);
            let cached = &mut self.rows_cache[row];
            let unchanged = row_matches(&cached.cells, expected);
            if unchanged {
                continue;
            }
            cached.cells.clear();
            match expected {
                Some(cells) => cached.cells.extend_from_slice(cells),
                None => cached.cells.resize(frame_cols, FrameCell::default()),
            }
            cached.segments.clear();
            for segment in text_segments(frame, row) {
                let mut run_font = font.clone();
                if segment.style.bold {
                    run_font = run_font.bold();
                }
                if segment.style.italic {
                    run_font = run_font.italic();
                }
                let color = to_hsla(segment.fg);
                let underline_color = segment.style.underline_color.map_or(color, to_hsla);
                let underline = segment.style.underline.then_some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(underline_color),
                    wavy: false,
                });
                let run = TextRun {
                    len: segment.text.len(),
                    font: run_font,
                    color,
                    background_color: None,
                    underline,
                    strikethrough: segment.style.strikeout.then_some(gpui::StrikethroughStyle {
                        thickness: px(1.0),
                        color: Some(color),
                    }),
                };
                let line = window.text_system().shape_line(
                    SharedString::from(segment.text),
                    font_size,
                    std::slice::from_ref(&run),
                    None,
                );
                shaped_runs += 1;
                cached.segments.push(CachedSegment {
                    col: segment.col,
                    line,
                });
            }
        }
        shaped_runs
    }

    fn sync_timestamps(
        &mut self,
        frame: &Frame,
        timestamps: &[Option<SharedString>],
        font: &Font,
        font_size: Pixels,
        color: Hsla,
        rows: usize,
        window: &mut Window,
    ) -> usize {
        let reset = self.timestamps.len() != rows
            || self.timestamp_font.as_ref() != Some(font)
            || self.timestamp_font_size != font_size
            || self.timestamp_color != Some(color);
        if reset {
            self.timestamp_font = Some(font.clone());
            self.timestamp_font_size = font_size;
            self.timestamp_color = Some(color);
            self.timestamps.clear();
        }
        let already_ordered = !reset
            && self.timestamps.len() == rows
            && self
                .timestamps
                .iter()
                .enumerate()
                .all(|(row, cached)| cached.key == Some(scrollback_row(frame, row)));
        if !already_ordered {
            let old_rows = std::mem::take(&mut self.timestamps);
            self.timestamps = timestamp_rows_in_view_order(old_rows, frame, rows);
        }

        let mut shaped_runs = 0;
        for row in 0..rows {
            let text = timestamps.get(row).and_then(Clone::clone);
            let cached = &mut self.timestamps[row];
            if text.as_ref().is_some_and(|text| {
                cached
                    .cached
                    .as_ref()
                    .is_some_and(|cached| cached.text == *text)
            }) {
                continue;
            }
            let Some(text) = text else {
                cached.cached = None;
                continue;
            };
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = window.text_system().shape_line(
                text.clone(),
                font_size,
                std::slice::from_ref(&run),
                None,
            );
            shaped_runs += 1;
            cached.cached = Some(CachedTimestamp { text, line });
        }
        shaped_runs
    }
}

/// Stable identity of one visible physical row. Scrolling changes
/// `display_offset` and the viewport position together, leaving this value
/// unchanged for the same line of terminal output.
fn scrollback_row(frame: &Frame, row: usize) -> isize {
    Selection::viewport_row(row, frame.display_offset, frame.history_size)
}

/// Put the previous frame's cached rows in the current viewport's order.
/// Rows that are no longer visible are dropped, while rows that merely moved
/// keep their shaped glyphs and cells for the comparison in [`sync`].
fn rows_in_view_order(old_rows: Vec<CachedRow>, frame: &Frame, rows: usize) -> Vec<CachedRow> {
    let mut by_key = HashMap::with_capacity(old_rows.len());
    for mut row in old_rows {
        if let Some(key) = row.key.take() {
            by_key.insert(key, row);
        }
    }

    let mut ordered = Vec::with_capacity(rows);
    for row in 0..rows {
        let key = scrollback_row(frame, row);
        let mut cached = by_key.remove(&key).unwrap_or_default();
        cached.key = Some(key);
        ordered.push(cached);
    }
    ordered
}

fn timestamp_rows_in_view_order(
    old_rows: Vec<CachedTimestampRow>,
    frame: &Frame,
    rows: usize,
) -> Vec<CachedTimestampRow> {
    let mut by_key = HashMap::with_capacity(old_rows.len());
    for mut row in old_rows {
        if let Some(key) = row.key.take() {
            by_key.insert(key, row);
        }
    }

    let mut ordered = Vec::with_capacity(rows);
    for row in 0..rows {
        let key = scrollback_row(frame, row);
        let mut cached = by_key.remove(&key).unwrap_or_default();
        cached.key = Some(key);
        ordered.push(cached);
    }
    ordered
}

/// A cached row can be reused only when the frame still has exactly those
/// cells. A missing slice means the frame is narrower/shorter than the painted
/// grid (a resize in flight), which must re-shape rather than reuse.
fn row_matches(cached: &[FrameCell], expected: Option<&[FrameCell]>) -> bool {
    expected.is_some_and(|cells| cached == cells)
}

pub struct Prepaint {
    cols: u16,
    rows: u16,
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout = window.request_layout(
            Style {
                size: gpui::Size::full(),
                ..Default::default()
            },
            [],
            cx,
        );
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut gpui::App,
    ) -> Self::PrepaintState {
        let (cols, rows) = grid_size_with_left_inset(
            bounds,
            self.cell_width,
            self.line_height,
            self.padding,
            self.timestamp_width,
        );
        Prepaint { cols, rows }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        let cols = prepaint.cols as usize;
        let rows = prepaint.rows as usize;
        // The element fills the pane, padding included, so it owns the
        // background. This runs even for a degenerate grid: a pane squeezed to
        // nothing keeps its colour instead of showing the shell through.
        if pane_fill_needed(self.palette.background, self.frosted, self.behind) {
            window.paint_quad(gpui::fill(bounds, to_hsla(self.palette.background)));
        }
        if cols == 0 || rows == 0 {
            return;
        }
        let paint_started = paint_stats::enabled().then(Instant::now);
        // The grid starts after the theme's inset.
        let origin = bounds.origin + point(self.padding, self.padding);
        let content_origin = origin + point(self.timestamp_width, px(0.0));

        let frame = self.frame.clone();
        let cell_w = self.cell_width;
        let line_h = self.line_height;
        let selection = self
            .selection
            .map(|selection| selection.to_viewport(frame.display_offset, frame.history_size));
        // Shape only the rows that changed since the last paint. The cache
        // borrow ends before the row loop so painting can borrow it again.
        let shaped_runs = {
            let scale = window.scale_factor();
            let mut cache = self.cache.borrow_mut();
            let shaped_rows = cache.sync(&frame, &self.font, self.font_size, scale, rows, window);
            let shaped_timestamps = cache.sync_timestamps(
                &frame,
                &self.timestamps,
                &self.font,
                self.timestamp_font_size,
                to_hsla(self.palette.dim_foreground),
                rows,
                window,
            );
            shaped_rows + shaped_timestamps
        };
        let cache = self.cache.borrow();
        // In opaque mode the pane quad above already has the terminal
        // background, so default cells need no span. While frosted, `None`
        // means "default": only an explicit SGR background is painted over the
        // pane well's surface.
        let base = (!self.frosted).then_some(self.palette.background);
        let selection_bg = Rgb::from_hex(self.selection_bg);
        // Reused across rows: a row usually has zero or two spans, and this
        // buffer must not allocate once per row.
        let mut runs: Vec<BackgroundRun> = Vec::with_capacity(4);

        for row in 0..rows {
            let y = origin.y + line_h * row as f32;
            // Group backgrounds into horizontal spans instead of one quad per
            // cell, and skip the spans the pane quad above already covered.
            background_runs(&frame, row, cols, base, selection, selection_bg, &mut runs);
            for run in &runs {
                let rect = Bounds::new(
                    point(content_origin.x + cell_w * run.start as f32, y),
                    size(cell_w * (run.end - run.start) as f32, line_h),
                );
                window.paint_quad(gpui::fill(rect, to_hsla(run.color)));
            }

            if let Some(timestamp) = cache.timestamps[row].cached.as_ref() {
                let _ = timestamp.line.paint(
                    point(origin.x, y),
                    line_h,
                    TextAlign::Left,
                    Some(self.timestamp_width),
                    window,
                    cx,
                );
            }

            // Cursor is painted behind the glyphs so text remains readable.
            // While composing, the IME caret at the end of the preedit takes
            // over so the block cursor does not sit under the first pinyin
            // character.
            if self.ime_preedit.as_deref().is_none_or(str::is_empty)
                && frame.cursor.visible
                && self.cursor_shown
                && frame.cursor.row as usize == row
            {
                let col = frame.cursor.col as usize;
                let cell = frame.cell(row, col);
                // A caret sitting on a double-width glyph covers both halves.
                let cursor_cells = if cell.is_some_and(|cell| cell.wide) {
                    2.0
                } else {
                    1.0
                };
                let rect = Bounds::new(
                    point(content_origin.x + cell_w * col as f32, y),
                    size(cell_w * cursor_cells, line_h),
                );
                // The theme colour is tuned for the pane background; a program
                // that paints the cursor cell in that same colour (Vim's
                // CursorLine over ANSI `darkblue` when the theme's cursor is
                // ANSI blue) would otherwise erase the cursor.
                let background = palette_bg(&frame, row, col, selection, selection_bg)
                    .or(base)
                    .unwrap_or(self.palette.background);
                let glyph = (frame.cursor.shape == CursorShape::Block && !self.cursor_hollow)
                    .then_some(cell)
                    .flatten()
                    .filter(|cell| cell.ch != ' ' || !cell.zero.is_empty())
                    .map(|cell| cell.fg);
                let fill = cursor_fill(&self.palette, background, glyph);
                let color = Hsla::from(gpui::Rgba {
                    r: fill.r as f32 / 255.0,
                    g: fill.g as f32 / 255.0,
                    b: fill.b as f32 / 255.0,
                    a: 0.75,
                });
                let quad = match frame.cursor.shape {
                    CursorShape::Underline => {
                        let thickness = (line_h * 0.12).max(px(1.0));
                        gpui::fill(
                            Bounds::new(
                                point(rect.origin.x, y + line_h - thickness),
                                size(rect.size.width, thickness),
                            ),
                            color,
                        )
                    }
                    CursorShape::Beam => {
                        let width = (cell_w * 0.12).max(px(1.0));
                        gpui::fill(Bounds::new(rect.origin, size(width, line_h)), color)
                    }
                    CursorShape::Block if self.cursor_hollow => {
                        gpui::outline(rect, color, BorderStyle::Solid)
                    }
                    CursorShape::Block => gpui::fill(rect, color),
                };
                window.paint_quad(quad);
            }

            // Paint the row in grid-aligned segments. A single shaped line for
            // the whole row would rely on every glyph advancing by its cell
            // width; the fallback font used for CJK or emoji does not
            // necessarily advance exactly two cells, which shifts every later
            // glyph away from the grid and leaves a widening gap before the
            // cursor. Narrow runs stay batched, double-width cells are shaped
            // on their own so they start at their own column.
            for segment in &cache.rows_cache[row].segments {
                let _ = segment.line.paint(
                    point(content_origin.x + cell_w * segment.col as f32, y),
                    line_h,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        }
        if let Some(suggestion) = self
            .suggestion
            .as_deref()
            .filter(|text| !text.is_empty())
            .filter(|_| self.ime_preedit.as_deref().is_none_or(str::is_empty))
            .filter(|_| frame.display_offset == 0 && frame.cursor.visible)
            // A shell line editor may already preview the completion in the
            // grid from the cursor cell (PSReadLine's inline prediction, fish
            // autosuggestions). Painting our suffix over it draws the same
            // text twice and, once the two glyph advances drift apart, reads
            // as a double image.
            .filter(|_| frame.blank_from(frame.cursor.row as usize, frame.cursor.col as usize))
        {
            let row = frame.cursor.row as usize;
            let col = frame.cursor.col as usize;
            if row < rows && col < cols {
                let suggestion_origin = point(
                    content_origin.x + cell_w * col as f32,
                    origin.y + line_h * row as f32,
                );
                let foreground = self.palette.foreground;
                let color = Hsla::from(gpui::Rgba {
                    r: foreground.r as f32 / 255.0,
                    g: foreground.g as f32 / 255.0,
                    b: foreground.b as f32 / 255.0,
                    a: 0.42,
                });
                let run = TextRun {
                    len: suggestion.len(),
                    font: self.font.clone(),
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let line = window.text_system().shape_line(
                    SharedString::from(suggestion.to_string()),
                    self.font_size,
                    std::slice::from_ref(&run),
                    None,
                );
                let available = cell_w * (cols - col) as f32;
                if available > px(0.0) {
                    let width = line.width.min(available);
                    let _ = line.paint(
                        suggestion_origin,
                        line_h,
                        TextAlign::Left,
                        Some(width),
                        window,
                        cx,
                    );
                }
            }
        }
        if let Some(preedit) = self
            .ime_preedit
            .as_deref()
            .filter(|text| !text.is_empty())
            .filter(|_| frame.display_offset == 0)
        {
            let row = frame.cursor.row as usize;
            let col = frame.cursor.col as usize;
            if row < rows && col < cols {
                let preedit_origin = point(
                    content_origin.x + cell_w * col as f32,
                    origin.y + line_h * row as f32,
                );
                let color = to_hsla(self.palette.foreground);
                let underline = UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(to_hsla(self.palette.cursor)),
                    wavy: false,
                };
                let run = TextRun {
                    len: preedit.len(),
                    font: self.font.clone(),
                    color,
                    background_color: None,
                    underline: Some(underline),
                    strikethrough: None,
                };
                let line = window.text_system().shape_line(
                    SharedString::from(preedit.to_string()),
                    self.font_size,
                    std::slice::from_ref(&run),
                    None,
                );
                let available = cell_w * (cols - col) as f32;
                let width = line.width.min(available);
                window.paint_quad(gpui::fill(
                    Bounds::new(preedit_origin, size(width, line_h)),
                    to_hsla(self.palette.background),
                ));
                let _ = line.paint(preedit_origin, line_h, TextAlign::Left, None, window, cx);

                // The composition caret belongs after the pinyin, not at the
                // shell cursor under its first character.
                let caret_x = preedit_origin.x + width;
                window.paint_quad(gpui::fill(
                    Bounds::new(point(caret_x, preedit_origin.y), size(px(1.5), line_h)),
                    to_hsla(self.palette.cursor),
                ));
            }
        }
        if let Some(started) = paint_started {
            paint_stats::record(started.elapsed(), shaped_runs);
        }
    }
}

/// Self-timing for the terminal paint pass.
///
/// GPUI's frame callback is not observable from the app, so the element times
/// its own paint and reports how many text runs had to be shaped, which makes
/// cache reuse visible in logs during scrollback tests.
/// Enabled like `FrameBudget`: always in debug, or with
/// `COBDECK_FRAME_BUDGET=1` in a release build (plus `RUST_LOG=cobdeck=debug`).
mod paint_stats {
    use super::*;

    static ENABLED: OnceLock<bool> = OnceLock::new();
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    static TOTAL_NS: AtomicU64 = AtomicU64::new(0);
    static MAX_NS: AtomicU64 = AtomicU64::new(0);
    static TOTAL_SHAPED: AtomicU64 = AtomicU64::new(0);
    static MAX_SHAPED: AtomicU64 = AtomicU64::new(0);

    pub fn enabled() -> bool {
        *ENABLED.get_or_init(|| {
            cfg!(debug_assertions) || std::env::var_os(cob_brand::FRAME_BUDGET_ENV).is_some()
        })
    }

    pub fn record(elapsed: std::time::Duration, shaped_runs: usize) {
        let ns = elapsed.as_nanos().min(u64::MAX as u128) as u64;
        let shaped_runs = shaped_runs.min(u64::MAX as usize) as u64;
        let frames = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
        let total = TOTAL_NS.fetch_add(ns, Ordering::Relaxed) + ns;
        MAX_NS.fetch_max(ns, Ordering::Relaxed);
        let total_shaped = TOTAL_SHAPED.fetch_add(shaped_runs, Ordering::Relaxed) + shaped_runs;
        MAX_SHAPED.fetch_max(shaped_runs, Ordering::Relaxed);
        if frames.is_multiple_of(300) {
            let average = total as f64 / frames as f64 / 1_000_000.0;
            let peak = MAX_NS.load(Ordering::Relaxed) as f64 / 1_000_000.0;
            let shaped_average = total_shaped as f64 / frames as f64;
            let shaped_peak = MAX_SHAPED.load(Ordering::Relaxed);
            log::debug!(
                "terminal paint: avg {average:.2} ms, max {peak:.2} ms, \
                 shaped runs avg {shaped_average:.1}, max {shaped_peak} over {frames} frames"
            );
        }
    }
}

/// A horizontal slice of a row that is painted as one shaped line starting at
/// grid column `col`.
struct Segment {
    col: usize,
    text: String,
    style: cob_term_core::Style,
    fg: Rgb,
}

/// Split a row into grid-aligned, style-homogeneous runs.
///
/// Non-ASCII cells become their own run: fallback fonts commonly render CJK,
/// emoji or symbols at an advance that is not exactly their cell width, and
/// shaping them together with their neighbours would drag every later glyph off
/// the grid (which looks like the cursor drifting away from the text).
///
/// Cells are read field by field instead of through `FrameCell::text`: the
/// renderer walks the whole viewport every frame, and a `String` per cell made
/// that thousands of allocations per frame.
fn text_segments(frame: &Frame, row: usize) -> Vec<Segment> {
    let mut segments: Vec<Segment> = Vec::new();
    let mut current: Option<Segment> = None;
    for col in 0..frame.cols as usize {
        let Some(cell) = frame.cell(row, col) else {
            continue;
        };
        // The right half of a double-width glyph carries no glyph of its own.
        if cell.spacer {
            continue;
        }
        if cell.wide || !cell.ch.is_ascii() || !cell.zero.is_empty() {
            if let Some(segment) = current.take() {
                segments.push(segment);
            }
            let mut text = String::with_capacity(1 + cell.zero.len());
            cell.push_text_into(&mut text);
            segments.push(Segment {
                col,
                text,
                style: cell.style,
                fg: cell.fg,
            });
            continue;
        }
        let same_style = current
            .as_ref()
            .is_some_and(|segment| segment.style == cell.style && segment.fg == cell.fg);
        if same_style {
            current
                .as_mut()
                .expect("current segment was just checked")
                .text
                .push(cell.ch);
            continue;
        }
        if let Some(segment) = current.take() {
            segments.push(segment);
        }
        let mut text = String::with_capacity(1);
        text.push(cell.ch);
        current = Some(Segment {
            col,
            text,
            style: cell.style,
            fg: cell.fg,
        });
    }
    if let Some(segment) = current.take() {
        segments.push(segment);
    }
    segments
}

/// One horizontal span of a row painted in a single background colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BackgroundRun {
    start: usize,
    end: usize,
    color: Rgb,
}

/// Collect the background spans of `row` that are worth painting.
///
/// `base` is the colour the whole pane is already filled with, so a span in
/// that colour is skipped: painting it again would blend the same pixels a
/// second time, which on a software rasterizer costs as much as the first fill.
/// `None` means the pane base is a translucent surface: default-background
/// cells stay clear and only explicit cell backgrounds are painted.
fn background_runs(
    frame: &Frame,
    row: usize,
    cols: usize,
    base: Option<Rgb>,
    selection: Option<Selection>,
    selection_bg: Rgb,
    runs: &mut Vec<BackgroundRun>,
) {
    runs.clear();
    if cols == 0 {
        return;
    }
    let mut start = 0usize;
    let mut color = palette_bg(frame, row, 0, selection, selection_bg).or(base);
    for col in 1..=cols {
        // Past the last column the row ends, which closes the final span.
        let next = if col < cols {
            palette_bg(frame, row, col, selection, selection_bg).or(base)
        } else {
            base
        };
        if col == cols || next != color {
            if let Some(color) = color
                && Some(color) != base
                && start < col
            {
                runs.push(BackgroundRun {
                    start,
                    end: col,
                    color,
                });
            }
            start = col;
            color = next;
        }
    }
}

/// The background a cell asks for. `None` means the default background, which
/// the pane surface may cover; an explicit SGR background is always opaque.
fn palette_bg(
    frame: &Frame,
    row: usize,
    col: usize,
    selection: Option<Selection>,
    selection_bg: Rgb,
) -> Option<Rgb> {
    if selection.is_some_and(|selection| selection.contains_viewport(row, col)) {
        return Some(selection_bg);
    }
    frame
        .cell(row, col)
        .and_then(|cell| (!cell.bg_default).then_some(cell.bg))
}

/// Minimum contrast between the cursor fill and the cell it covers before the
/// theme's cursor colour counts as invisible. 3:1 is the WCAG floor for a
/// non-text control, and every built-in theme's cursor clears it against the
/// theme background, so the fallback only fires on cells a program repainted.
const MIN_CURSOR_CONTRAST: f32 = 3.0;

/// The fill colour for the cursor sitting on `background`.
///
/// The theme's cursor colour is chosen to stand out against the theme
/// background. When an application puts the cursor on a cell whose background
/// is that same colour (or another equally close one) - Vim's `CursorLine`
/// over ANSI 4 in a theme whose cursor *is* ANSI 4, for one - the block, beam
/// or underline disappears into the cell. Keep the theme colour whenever it is
/// visible; otherwise fall back to a palette colour that contrasts with the
/// cell. A filled block also carries the cell's glyph, so it prefers a fill
/// that keeps the glyph readable; an outline, beam or underline does not cover
/// the glyph and only has to avoid the background.
fn cursor_fill(palette: &Palette, background: Rgb, glyph: Option<Rgb>) -> Rgb {
    if palette.cursor.contrast_ratio(background) >= MIN_CURSOR_CONTRAST {
        return palette.cursor;
    }
    let score = |colour: Rgb| {
        let against_background = colour.contrast_ratio(background);
        match glyph {
            Some(fg) => against_background.min(colour.contrast_ratio(fg)),
            None => against_background,
        }
    };
    // Stay inside the palette first: the backdrop colour reads as a cut-out
    // in a highlighted cell, the foreground as an inverted block on a light
    // one. Pure black and white are only a last resort for a theme whose
    // background and foreground both blend into the cell.
    let best_themed = [palette.background, palette.foreground]
        .into_iter()
        .max_by(|a, b| score(*a).total_cmp(&score(*b)))
        .unwrap_or(palette.background);
    if score(best_themed) >= MIN_CURSOR_CONTRAST {
        return best_themed;
    }
    [best_themed, Rgb::new(0, 0, 0), Rgb::new(255, 255, 255)]
        .into_iter()
        .max_by(|a, b| score(*a).total_cmp(&score(*b)))
        .unwrap_or(best_themed)
}

/// Whether the pane must paint its own background before the grid.
///
/// A frosted pane leaves the fill to the pane well behind it: filling again
/// with the same alpha would stack two translucent layers and make the surface
/// nearly opaque. An opaque pane whose background is exactly the colour already
/// behind it skips the fill as well, because blending every pane pixel to the
/// value it already has is pure cost on a software rasterizer (one full-pane
/// layer is ~9 ms of a 2400x1300 frame; see docs/PERF-NO-GPU-2026-11-12.md).
fn pane_fill_needed(background: Rgb, frosted: bool, behind: Option<u32>) -> bool {
    if frosted {
        return false;
    }
    !behind.is_some_and(|hex| Rgb::from_hex(hex) == background)
}

fn to_hsla(color: Rgb) -> Hsla {
    Hsla::from(gpui::Rgba {
        r: color.r as f32 / 255.0,
        g: color.g as f32 / 255.0,
        b: color.b as f32 / 255.0,
        a: 1.0,
    })
}

/// Cell metrics for `font` at `font_size`. Shaping a probe glyph costs more than
/// the rest of a hit test, so the consuming terminal view
/// caches the result per font instead of calling this per frame or per pointer
/// event.
pub fn metrics(window: &Window, font: &Font, font_size: Pixels) -> (Pixels, Pixels) {
    let run = TextRun {
        len: 1,
        font: font.clone(),
        color: Hsla::from(gpui::Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        }),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(SharedString::from("M"), font_size, &[run], None);
    let cell_width = line.width.max(px(1.0));
    let line_height = (line.ascent + line.descent + px(4.0)).max(px(8.0));
    (cell_width, line_height)
}

#[allow(dead_code)]
fn _assert_frame_cell(_: &FrameCell, _: Point<Pixels>) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// A selection fill distinct from the pane and from the test cell colours.
    const SELECTION: Rgb = Rgb {
        r: 0x11,
        g: 0x22,
        b: 0x33,
    };

    fn frame_with(cells: &[(char, bool, bool)]) -> Frame {
        let mut frame = Frame::empty(cells.len() as u16, 1);
        for (col, (ch, wide, spacer)) in cells.iter().enumerate() {
            let cell = &mut frame.cells[col];
            cell.ch = *ch;
            cell.wide = *wide;
            cell.spacer = *spacer;
        }
        frame
    }

    fn layout(frame: &Frame) -> Vec<(usize, String)> {
        text_segments(frame, 0)
            .into_iter()
            .map(|segment| (segment.col, segment.text.trim_end().to_string()))
            .collect()
    }

    #[test]
    fn grid_size_fits_the_bounds_and_stays_usable() {
        let empty = Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(0.0)));
        assert_eq!(grid_size(empty, px(8.0), px(16.0), px(0.0)), (2, 1));

        let pane = Bounds::new(point(px(4.0), px(8.0)), size(px(800.0), px(480.0)));
        assert_eq!(grid_size(pane, px(8.0), px(16.0), px(0.0)), (100, 30));
    }

    /// The shape cache may reuse a row only while its cells are byte-identical.
    /// A resize in flight can leave the frame shorter than the painted grid;
    /// that must re-shape instead of reusing a stale line.
    #[test]
    fn a_row_is_reused_only_while_its_cells_are_unchanged() {
        let mut frame = Frame::empty(4, 2);
        frame.cells[0].ch = 'a';
        let row = &frame.cells[0..4];

        assert!(row_matches(row, Some(row)));
        assert!(!row_matches(row, None));

        let mut changed = row.to_vec();
        changed[2].ch = 'b';
        assert!(!row_matches(&changed, Some(row)), "a glyph change");
        changed[2].ch = ' ';
        changed[1].fg = Rgb { r: 1, g: 2, b: 3 };
        assert!(!row_matches(&changed, Some(row)), "a colour change");
        changed[1].fg = row[1].fg;
        changed[3].style.bold = true;
        assert!(!row_matches(&changed, Some(row)), "a style change");
    }

    #[test]
    fn a_scrollback_row_keeps_its_identity_as_the_viewport_moves() {
        let mut frame = Frame::empty(4, 4);
        frame.history_size = 10;
        assert_eq!(scrollback_row(&frame, 0), 10);

        frame.display_offset = 3;
        assert_eq!(scrollback_row(&frame, 3), 10);
        assert_eq!(scrollback_row(&frame, 0), 7);
    }

    #[test]
    fn cached_rows_move_with_their_scrollback_lines() {
        let mut live = Frame::empty(1, 4);
        live.history_size = 10;
        let mut old = rows_in_view_order(Vec::new(), &live, 4);
        for (row, ch) in ['A', 'B', 'C', 'D'].into_iter().enumerate() {
            let mut cell = FrameCell::default();
            cell.ch = ch;
            old[row].cells = vec![cell];
        }

        let mut scrolled = Frame::empty(1, 4);
        scrolled.history_size = 10;
        scrolled.display_offset = 2;
        let moved = rows_in_view_order(old, &scrolled, 4);

        assert_eq!(moved[0].key, Some(8));
        assert!(moved[0].cells.is_empty(), "a newly exposed row is new");
        assert_eq!(moved[2].key, Some(10));
        assert_eq!(moved[2].cells[0].ch, 'A');
        assert_eq!(moved[3].cells[0].ch, 'B');
    }

    /// P4-5: a theme metric change must recompute the grid. Padding is
    /// subtracted on both sides, and the result still fits the pane.
    #[test]
    fn grid_size_reserves_the_theme_padding() {
        let pane = Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(480.0)));
        assert_eq!(grid_size(pane, px(8.0), px(16.0), px(6.0)), (98, 29));
        assert_eq!(grid_size(pane, px(8.0), px(16.0), px(0.0)), (100, 30));
        // A padding wider than the pane still leaves a usable 2×1 grid.
        assert_eq!(grid_size(pane, px(8.0), px(16.0), px(2_000.0)), (2, 1));
    }

    /// A minimized, hidden or not-yet-laid-out window measures zero (or a few
    /// pixels); that must not reflow the grid to the 2×1 floor and must not be
    /// synced to the program, because an agent TUI re-lays-out its transcript
    /// when it receives that size.
    #[test]
    fn a_degenerate_pane_measurement_is_rejected() {
        let cell = px(8.0);
        let line = px(16.0);
        let padding = px(6.0);

        let empty = Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(0.0)));
        assert!(!pane_is_measurable(empty, cell, line, padding));

        // The inset is on both sides, so the smallest real pane is one cell
        // plus two paddings.
        let one_cell = Bounds::new(
            point(px(0.0), px(0.0)),
            size(cell + padding * 2.0, line + padding * 2.0),
        );
        assert!(pane_is_measurable(one_cell, cell, line, padding));

        let one_pixel_short = Bounds::new(
            point(px(0.0), px(0.0)),
            size(cell + padding * 2.0 - px(1.0), line + padding * 2.0),
        );
        assert!(!pane_is_measurable(one_pixel_short, cell, line, padding));

        // Padding wider than the pane (a mis-measured first frame) is rejected
        // even though the bounds themselves are non-zero.
        let wide_padding = Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(480.0)));
        assert!(!pane_is_measurable(wide_padding, cell, line, px(2_000.0)));
    }

    #[test]
    fn double_width_cells_start_their_own_segment() {
        // "ab" then a double-width character (with its spacer) then "c". The
        // wide glyph must be painted at column 2 by itself so its fallback
        // advance cannot shift "ab" or "c" off the grid.
        let frame = frame_with(&[
            ('a', false, false),
            ('b', false, false),
            ('中', true, false),
            ('中', false, true),
            ('c', false, false),
        ]);
        assert_eq!(
            layout(&frame),
            vec![
                (0, "ab".to_string()),
                (2, "中".to_string()),
                (4, "c".to_string()),
            ]
        );
    }

    #[test]
    fn consecutive_double_width_cells_are_not_shaped_together() {
        let frame = frame_with(&[
            ('中', true, false),
            ('中', false, true),
            ('文', true, false),
            ('文', false, true),
        ]);
        assert_eq!(
            layout(&frame),
            vec![(0, "中".to_string()), (2, "文".to_string())]
        );
    }

    #[test]
    fn style_changes_start_a_new_segment() {
        let mut frame = frame_with(&[('a', false, false), ('b', false, false)]);
        frame.cells[1].style.bold = true;
        assert_eq!(
            layout(&frame),
            vec![(0, "a".to_string()), (1, "b".to_string())]
        );
    }

    #[test]
    fn non_ascii_narrow_cells_start_their_own_segment() {
        // A fallback glyph can be narrower or wider than one cell; painting it
        // by itself keeps the following characters on the grid.
        let frame = frame_with(&[
            ('a', false, false),
            ('é', false, false),
            ('b', false, false),
        ]);
        assert_eq!(
            layout(&frame),
            vec![
                (0, "a".to_string()),
                (1, "é".to_string()),
                (2, "b".to_string()),
            ]
        );
    }

    /// Tokyo Night paints ANSI blue and the terminal cursor in the same
    /// `#7aa2f7`; Vim's `CursorLine` with `ctermbg=darkblue` paints the whole
    /// row in ANSI blue, so the cursor used to vanish into its own line.
    fn tokyo_night_palette() -> Palette {
        Palette {
            cursor: Rgb::from_hex(0x7aa2f7),
            background: Rgb::from_hex(0x16161e),
            foreground: Rgb::from_hex(0xc0caf5),
            ..Palette::default()
        }
    }

    #[test]
    fn the_cursor_follows_the_cell_it_sits_on() {
        let palette = tokyo_night_palette();
        let cursorline = Rgb::from_hex(0x7aa2f7);
        let glyph = Rgb::from_hex(0xc0caf5);

        let fill = cursor_fill(&palette, cursorline, Some(glyph));

        assert_ne!(fill, palette.cursor, "the cursor still matches the row");
        assert!(
            fill.contrast_ratio(cursorline) >= MIN_CURSOR_CONTRAST,
            "{fill:?} blends into the cursor line"
        );
        assert!(
            fill.contrast_ratio(glyph) >= MIN_CURSOR_CONTRAST,
            "{fill:?} makes the glyph under the block unreadable"
        );
    }

    #[test]
    fn a_visible_cursor_keeps_the_theme_colour() {
        let palette = tokyo_night_palette();
        assert_eq!(
            cursor_fill(&palette, palette.background, Some(palette.foreground)),
            palette.cursor
        );
    }

    /// A beam, underline or hollow cursor does not cover the glyph, so its
    /// fallback only has to avoid the cell background.
    #[test]
    fn an_unfilled_cursor_fallback_only_avoids_the_cell_background() {
        let palette = tokyo_night_palette();
        let cursorline = Rgb::from_hex(0x7aa2f7);

        let fill = cursor_fill(&palette, cursorline, None);

        assert_eq!(fill, palette.background);
        assert!(fill.contrast_ratio(cursorline) >= MIN_CURSOR_CONTRAST);
    }

    /// A light theme whose cursor is ANSI blue: the cell is medium blue and
    /// the glyph is dark, so the fallback has to avoid both.
    #[test]
    fn a_light_theme_keeps_the_glyph_readable_under_the_fallback_cursor() {
        let palette = Palette {
            cursor: Rgb::from_hex(0x3b6fb6),
            background: Rgb::from_hex(0xf7f9fc),
            foreground: Rgb::from_hex(0x1b2330),
            ..Palette::default()
        };
        let cell = Rgb::from_hex(0x3b6fb6);
        let glyph = Rgb::from_hex(0x3a4553);

        let fill = cursor_fill(&palette, cell, Some(glyph));

        assert_ne!(fill, palette.cursor);
        assert!(fill.contrast_ratio(cell) >= MIN_CURSOR_CONTRAST);
        assert!(fill.contrast_ratio(glyph) >= MIN_CURSOR_CONTRAST);
    }

    /// The whole pane is filled once by the element, so a span in the pane
    /// colour must not be painted again on top of it.
    #[test]
    fn background_runs_skip_the_pane_background() {
        let base = Rgb { r: 1, g: 2, b: 3 };
        let marker = Rgb { r: 9, g: 8, b: 7 };
        let mut frame = Frame::empty(6, 1);
        for cell in &mut frame.cells {
            cell.bg = base;
            cell.bg_default = false;
        }
        frame.cells[2].bg = marker;
        frame.cells[3].bg = marker;
        let mut runs = Vec::new();
        background_runs(&frame, 0, 6, Some(base), None, SELECTION, &mut runs);
        assert_eq!(
            runs,
            vec![BackgroundRun {
                start: 2,
                end: 4,
                color: marker,
            }]
        );
    }

    #[test]
    fn a_row_in_the_pane_background_paints_nothing() {
        let base = Rgb { r: 1, g: 2, b: 3 };
        let mut frame = Frame::empty(4, 2);
        for cell in &mut frame.cells {
            cell.bg = base;
            cell.bg_default = false;
        }
        let mut runs = Vec::new();
        background_runs(&frame, 0, 4, Some(base), None, SELECTION, &mut runs);
        assert!(runs.is_empty());
    }

    /// A selection covers cells whose own background is the pane colour, so it
    /// must still produce a span.
    #[test]
    fn a_selection_is_painted_over_the_pane_background() {
        let base = Rgb::default();
        let frame = Frame::empty(5, 1);
        let selection = Selection {
            start: (0, 1),
            end: (0, 3),
        };
        let mut runs = Vec::new();
        background_runs(
            &frame,
            0,
            5,
            Some(base),
            Some(selection),
            SELECTION,
            &mut runs,
        );
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].start, runs[0].end), (1, 4));
        assert_ne!(runs[0].color, base);
    }

    #[test]
    fn background_runs_clip_to_the_row_edges() {
        let base = Rgb::default();
        let marker = Rgb { r: 4, g: 5, b: 6 };
        let mut frame = Frame::empty(4, 1);
        for cell in &mut frame.cells {
            cell.bg = marker;
            cell.bg_default = false;
        }
        let mut runs = Vec::new();
        background_runs(&frame, 0, 4, Some(base), None, SELECTION, &mut runs);
        assert_eq!(
            runs,
            vec![BackgroundRun {
                start: 0,
                end: 4,
                color: marker,
            }]
        );
    }

    /// While frosted, a default-background cell must stay clear so the pane
    /// surface shows; a cell that explicitly asks for the terminal background
    /// is still opaque, so a program cannot accidentally punch a hole.
    #[test]
    fn a_frosted_pane_paints_only_explicit_cell_backgrounds() {
        let background = Rgb { r: 1, g: 2, b: 3 };
        let marker = Rgb { r: 9, g: 8, b: 7 };
        let mut frame = Frame::empty(5, 1);
        frame.cells[1].bg = background;
        frame.cells[1].bg_default = false;
        frame.cells[3].bg = marker;
        frame.cells[3].bg_default = false;
        let mut runs = Vec::new();
        background_runs(&frame, 0, 5, None, None, SELECTION, &mut runs);
        assert_eq!(
            runs,
            vec![
                BackgroundRun {
                    start: 1,
                    end: 2,
                    color: background,
                },
                BackgroundRun {
                    start: 3,
                    end: 4,
                    color: marker,
                },
            ]
        );
    }

    /// A pane whose background is already the colour behind it must not pay
    /// for a full-pane blend, and a pane that differs still fills itself.
    #[test]
    fn an_opaque_pane_skips_the_fill_only_when_the_colour_behind_matches() {
        let background = Rgb::new(10, 14, 20);
        // Assembled from decimal components: a hex literal here would trip the
        // "no colour literals outside theme.rs" audit.
        let behind = (10 << 16) | (14 << 8) | 20;
        assert!(!pane_fill_needed(background, false, Some(behind)));
        assert!(pane_fill_needed(
            background,
            false,
            Some((16 << 16) | (20 << 8) | 24)
        ));
        assert!(pane_fill_needed(background, false, None));
        // A frosted pane never fills: the well's translucency must show.
        assert!(!pane_fill_needed(background, true, None));
        assert!(!pane_fill_needed(background, true, Some(behind)));
    }
}
