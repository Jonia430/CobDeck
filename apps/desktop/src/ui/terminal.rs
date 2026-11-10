//! The terminal renderer. It paints immutable frames; it never parses bytes.

use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use cob_term::{Frame, FrameCell, Palette, Rgb};
use gpui::{
    Bounds, Element, Font, GlobalElementId, Hsla, InspectorElementId, LayoutId, Pixels, Point,
    SharedString, Style, TextRun, UnderlineStyle, Window, point, px, size,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub start: (usize, usize),
    pub end: (usize, usize),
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

    pub fn contains(self, row: usize, col: usize) -> bool {
        let selection = self.normalized();
        let position = (row, col);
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
    let width = (bounds.size.width - padding * 2.0).max(cell_width);
    let height = (bounds.size.height - padding * 2.0).max(line_height);
    let cols = ((width / cell_width).floor() as i64).clamp(2, 500) as u16;
    let rows = ((height / line_height).floor() as i64).clamp(1, 300) as u16;
    (cols, rows)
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
}

pub struct Prepaint {
    cols: u16,
    rows: u16,
}

impl gpui::IntoElement for TerminalElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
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
        let (cols, rows) = grid_size(bounds, self.cell_width, self.line_height, self.padding);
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
        window.paint_quad(gpui::fill(bounds, to_hsla(self.palette.background)));
        if cols == 0 || rows == 0 {
            return;
        }
        let paint_started = paint_stats::enabled().then(Instant::now);
        // The grid starts after the theme's inset.
        let origin = bounds.origin + point(self.padding, self.padding);

        let frame = self.frame.clone();
        let cell_w = self.cell_width;
        let line_h = self.line_height;
        let selection = self.selection;
        // Reused across rows: a row usually has zero or two spans, and this
        // buffer must not allocate once per row.
        let mut runs: Vec<BackgroundRun> = Vec::with_capacity(4);

        for row in 0..rows {
            let y = origin.y + line_h * row as f32;
            // Group backgrounds into horizontal spans instead of one quad per
            // cell, and skip the spans the pane quad above already covered.
            background_runs(
                &frame,
                row,
                cols,
                self.palette.background,
                selection,
                &mut runs,
            );
            for run in &runs {
                let rect = Bounds::new(
                    point(origin.x + cell_w * run.start as f32, y),
                    size(cell_w * (run.end - run.start) as f32, line_h),
                );
                window.paint_quad(gpui::fill(rect, to_hsla(run.color)));
            }

            // Cursor is painted behind the glyphs so text remains readable.
            if frame.cursor.visible && frame.cursor.row as usize == row {
                let col = frame.cursor.col as usize;
                // A caret sitting on a double-width glyph covers both halves.
                let cursor_cells = if frame.cell(row, col).is_some_and(|cell| cell.wide) {
                    2.0
                } else {
                    1.0
                };
                let rect = Bounds::new(
                    point(origin.x + cell_w * col as f32, y),
                    size(cell_w * cursor_cells, line_h),
                );
                let color = Hsla::from(gpui::Rgba {
                    r: self.palette.cursor.r as f32 / 255.0,
                    g: self.palette.cursor.g as f32 / 255.0,
                    b: self.palette.cursor.b as f32 / 255.0,
                    a: 0.75,
                });
                window.paint_quad(gpui::fill(rect, color));
            }

            // Paint the row in grid-aligned segments. A single shaped line for
            // the whole row would rely on every glyph advancing by its cell
            // width; the fallback font used for CJK or emoji does not
            // necessarily advance exactly two cells, which shifts every later
            // glyph away from the grid and leaves a widening gap before the
            // cursor. Narrow runs stay batched, double-width cells are shaped
            // on their own so they start at their own column.
            for segment in text_segments(&frame, row) {
                let mut font = self.font.clone();
                if segment.style.bold {
                    font = font.bold();
                }
                if segment.style.italic {
                    font = font.italic();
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
                    font,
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
                    self.font_size,
                    std::slice::from_ref(&run),
                    None,
                );
                let _ = line.paint(
                    point(origin.x + cell_w * segment.col as f32, y),
                    line_h,
                    window,
                    cx,
                );
            }
        }
        if let Some(started) = paint_started {
            paint_stats::record(started.elapsed());
        }
    }
}

/// Self-timing for the terminal paint pass.
///
/// GPUI's frame callback is not observable from the app, so the element times
/// its own paint. Shaping every visible segment on every frame is the cost
/// PERF-03 wants measured before a `ShapedLine` cache is worth its complexity.
/// Enabled like `FrameBudget`: always in debug, or with
/// `COBDECK_FRAME_BUDGET=1` in a release build (plus `RUST_LOG=cobdeck=debug`).
mod paint_stats {
    use super::*;

    static ENABLED: OnceLock<bool> = OnceLock::new();
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    static TOTAL_NS: AtomicU64 = AtomicU64::new(0);
    static MAX_NS: AtomicU64 = AtomicU64::new(0);

    pub fn enabled() -> bool {
        *ENABLED.get_or_init(|| {
            cfg!(debug_assertions) || std::env::var_os(cob_brand::FRAME_BUDGET_ENV).is_some()
        })
    }

    pub fn record(elapsed: std::time::Duration) {
        let ns = elapsed.as_nanos().min(u64::MAX as u128) as u64;
        let frames = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
        let total = TOTAL_NS.fetch_add(ns, Ordering::Relaxed) + ns;
        MAX_NS.fetch_max(ns, Ordering::Relaxed);
        if frames.is_multiple_of(300) {
            let average = total as f64 / frames as f64 / 1_000_000.0;
            let peak = MAX_NS.load(Ordering::Relaxed) as f64 / 1_000_000.0;
            log::debug!(
                "terminal paint: avg {average:.2} ms, max {peak:.2} ms over {frames} frames"
            );
        }
    }
}

/// A horizontal slice of a row that is painted as one shaped line starting at
/// grid column `col`.
struct Segment {
    col: usize,
    text: String,
    style: cob_term::Style,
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
        if cell.wide || !cell.ch.is_ascii() || cell.zero_len > 0 {
            if let Some(segment) = current.take() {
                segments.push(segment);
            }
            let mut text = String::with_capacity(1 + cell.zero_len as usize);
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
/// Selection colour always differs from `base`, so a selection is unaffected.
fn background_runs(
    frame: &Frame,
    row: usize,
    cols: usize,
    base: Rgb,
    selection: Option<Selection>,
    runs: &mut Vec<BackgroundRun>,
) {
    runs.clear();
    if cols == 0 {
        return;
    }
    let mut start = 0usize;
    let mut color = palette_bg(frame, row, 0, selection).unwrap_or(base);
    for col in 1..=cols {
        // Past the last column the row ends, which closes the final span.
        let next = if col < cols {
            palette_bg(frame, row, col, selection).unwrap_or(base)
        } else {
            base
        };
        if col == cols || next != color {
            if color != base && start < col {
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

fn palette_bg(frame: &Frame, row: usize, col: usize, selection: Option<Selection>) -> Option<Rgb> {
    if selection.is_some_and(|selection| selection.contains(row, col)) {
        return Some(Rgb {
            r: 0x36,
            g: 0x4f,
            b: 0x6b,
        });
    }
    frame.cell(row, col).map(|cell| cell.bg)
}

fn to_hsla(color: Rgb) -> Hsla {
    Hsla::from(gpui::Rgba {
        r: color.r as f32 / 255.0,
        g: color.g as f32 / 255.0,
        b: color.b as f32 / 255.0,
        a: 1.0,
    })
}

/// A small helper used by the view to compute metrics once per frame.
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

    /// The whole pane is filled once by the element, so a span in the pane
    /// colour must not be painted again on top of it.
    #[test]
    fn background_runs_skip_the_pane_background() {
        let base = Rgb { r: 1, g: 2, b: 3 };
        let marker = Rgb { r: 9, g: 8, b: 7 };
        let mut frame = Frame::empty(6, 1);
        for cell in &mut frame.cells {
            cell.bg = base;
        }
        frame.cells[2].bg = marker;
        frame.cells[3].bg = marker;
        let mut runs = Vec::new();
        background_runs(&frame, 0, 6, base, None, &mut runs);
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
        }
        let mut runs = Vec::new();
        background_runs(&frame, 0, 4, base, None, &mut runs);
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
        background_runs(&frame, 0, 5, base, Some(selection), &mut runs);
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
        }
        let mut runs = Vec::new();
        background_runs(&frame, 0, 4, base, None, &mut runs);
        assert_eq!(
            runs,
            vec![BackgroundRun {
                start: 0,
                end: 4,
                color: marker,
            }]
        );
    }
}
