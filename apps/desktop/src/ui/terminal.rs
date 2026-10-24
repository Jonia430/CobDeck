//! The terminal renderer. It paints immutable frames; it never parses bytes.

use std::sync::{Arc, Mutex};

use gpui::{
    Bounds, Element, Font, GlobalElementId, Hsla, InspectorElementId, LayoutId, Pixels, Point,
    SharedString, Style, TextRun, UnderlineStyle, Window, point, px, size,
};
use hive_session::SessionHandle;
use hive_term::{Frame, FrameCell, Palette, Rgb};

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

pub struct TerminalElement {
    pub frame: Arc<Frame>,
    pub font: Font,
    pub font_size: Pixels,
    pub cell_width: Pixels,
    pub line_height: Pixels,
    pub palette: Palette,
    pub session: Arc<SessionHandle>,
    pub last_size: Arc<Mutex<(u16, u16)>>,
    pub bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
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
        let cols = ((bounds.size.width / self.cell_width).floor() as i64).clamp(2, 500) as u16;
        let rows = ((bounds.size.height / self.line_height).floor() as i64).clamp(1, 300) as u16;
        *self.bounds.lock().unwrap() = Some(bounds);
        let mut last = self.last_size.lock().unwrap();
        if *last != (cols, rows) {
            *last = (cols, rows);
            // Ordered command: the session actor applies this after draining
            // output that arrived before the resize.
            self.session.resize(cols, rows);
        }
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
        if cols == 0 || rows == 0 {
            return;
        }
        let origin = bounds.origin;
        window.paint_quad(gpui::fill(bounds, to_hsla(self.palette.background)));

        let frame = self.frame.clone();
        let cell_w = self.cell_width;
        let line_h = self.line_height;
        let selection = self.selection;

        for row in 0..rows {
            let y = origin.y + line_h * row as f32;
            let mut run_start = 0usize;
            let mut current_bg =
                palette_bg(&frame, row, 0, selection).unwrap_or(self.palette.background);
            let mut run_color = current_bg;

            // Group backgrounds into horizontal spans instead of one quad per
            // cell. Empty space is still painted so the viewport has no gaps.
            for col in 1..=cols {
                let bg = if col < cols {
                    palette_bg(&frame, row, col, selection).unwrap_or(self.palette.background)
                } else {
                    // Sentinel that forces the final span to flush.
                    Rgb {
                        r: u8::MAX,
                        g: u8::MAX,
                        b: u8::MAX,
                    }
                };
                if bg != current_bg || col == cols {
                    if run_start < col {
                        let rect = Bounds::new(
                            point(origin.x + cell_w * run_start as f32, y),
                            size(cell_w * (col - run_start) as f32, line_h),
                        );
                        window.paint_quad(gpui::fill(rect, to_hsla(run_color)));
                    }
                    current_bg = bg;
                    run_color = bg;
                    run_start = col;
                }
            }

            // Cursor is painted behind the glyphs so text remains readable.
            if frame.cursor.visible && frame.cursor.row as usize == row {
                let col = frame.cursor.col as usize;
                let rect = Bounds::new(
                    point(origin.x + cell_w * col as f32, y),
                    size(
                        cell_w,
                        match frame.cursor.shape {
                            hive_term::CursorShape::Beam => line_h,
                            _ => line_h,
                        },
                    ),
                );
                let color = Hsla::from(gpui::Rgba {
                    r: self.palette.cursor.r as f32 / 255.0,
                    g: self.palette.cursor.g as f32 / 255.0,
                    b: self.palette.cursor.b as f32 / 255.0,
                    a: 0.75,
                });
                window.paint_quad(gpui::fill(rect, color));
            }

            let mut text = String::with_capacity(cols);
            let mut runs: Vec<TextRun> = Vec::new();
            let mut current: Option<(TextRun, usize)> = None;

            for col in 0..cols {
                let Some(cell) = frame.cell(row, col) else {
                    continue;
                };
                if cell.spacer {
                    continue;
                }
                let cell_text = cell.text();
                if cell_text.is_empty() {
                    continue;
                }
                let style = cell.style;
                let font = if style.bold {
                    self.font.clone().bold()
                } else {
                    self.font.clone()
                };
                let font = if style.italic { font.italic() } else { font };
                let color = to_hsla(cell.fg);
                let underline = style.underline.then_some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(color),
                    wavy: false,
                });
                let key = (font.clone(), color, underline.is_some(), style.strikeout);

                if let Some((run, len)) = &mut current {
                    if run.font == key.0
                        && run.color == key.1
                        && run.underline.is_some() == key.2
                        && run.strikethrough.is_some() == key.3
                    {
                        *len += cell_text.len();
                        text.push_str(&cell_text);
                        continue;
                    }
                }
                if let Some((run, len)) = current.take() {
                    let mut run = run;
                    run.len = len;
                    runs.push(run);
                }
                text.push_str(&cell_text);
                current = Some((
                    TextRun {
                        len: 0,
                        font,
                        color,
                        background_color: None,
                        underline,
                        strikethrough: style.strikeout.then_some(gpui::StrikethroughStyle {
                            thickness: px(1.0),
                            color: Some(color),
                        }),
                    },
                    cell_text.len(),
                ));
            }

            if let Some((mut run, len)) = current.take() {
                run.len = len;
                runs.push(run);
            }

            if !text.is_empty() && !runs.is_empty() {
                let line = window.text_system().shape_line(
                    SharedString::from(text),
                    self.font_size,
                    &runs,
                    None,
                );
                let _ = line.paint(point(origin.x, y), line_h, window, cx);
            }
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
