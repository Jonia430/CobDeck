//! Pure frame snapshot and delta models shared by a session authority and its
//! remote projections.
//!
//! This module owns only plain data and algorithms:
//!
//! - [`FrameData`], [`CellData`] and [`StyleData`] mirror every field of the
//!   immutable [`Frame`] snapshot, including the renderer cache markers, so a
//!   snapshot can cross a serialization boundary and be rebuilt without losing
//!   information.
//! - [`FrameDelta`] carries the minimal cell and scalar-field changes between
//!   two frames of the same dimensions and can be applied to a matching frame
//!   with strict validation.
//!
//! Nothing here parses ANSI, creates a terminal, or keeps a second grid: the
//! caller always supplies the authoritative [`Frame`] produced by the session's
//! single terminal.

use std::fmt;
use std::sync::Arc;
use std::time::SystemTime;

use crate::color::Rgb;
use crate::frame::{Cursor, Frame, FrameCell, Modes, Style};

/// Every SGR attribute carried by a [`FrameCell`], including the marker that
/// tells a palette change whether the underline colour is a baked colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StyleData {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// SGR 58 underline colour, already resolved against the active palette.
    pub underline_color: Option<Rgb>,
    /// The underline colour is a fixed SGR colour that does not follow the
    /// active palette.
    pub underline_color_cached: bool,
    pub strikeout: bool,
}

impl StyleData {
    pub fn from_style(style: &Style) -> Self {
        Self {
            bold: style.bold,
            italic: style.italic,
            underline: style.underline,
            underline_color: style.underline_color,
            underline_color_cached: style.underline_color_cached,
            strikeout: style.strikeout,
        }
    }

    pub fn into_style(self) -> Style {
        Style {
            bold: self.bold,
            italic: self.italic,
            underline: self.underline,
            underline_color: self.underline_color,
            underline_color_cached: self.underline_color_cached,
            strikeout: self.strikeout,
        }
    }
}

impl From<&Style> for StyleData {
    fn from(style: &Style) -> Self {
        Self::from_style(style)
    }
}

impl From<StyleData> for Style {
    fn from(style: StyleData) -> Self {
        style.into_style()
    }
}

/// Every field of a [`FrameCell`], including the cache markers and wide-cell
/// flags, as plain owned data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellData {
    pub ch: char,
    /// The rest of the grapheme cluster, without the base character.
    pub zero: Box<[char]>,
    pub fg: Rgb,
    pub bg: Rgb,
    /// `fg` is a fixed colour baked by the application rather than resolved
    /// from the active palette.
    pub fg_cached: bool,
    /// Same as `fg_cached`, for the background.
    pub bg_cached: bool,
    /// The cell has no explicit background (SGR default).
    pub bg_default: bool,
    pub style: StyleData,
    /// The left half of a double-width character.
    pub wide: bool,
    /// The right half of a double-width character.
    pub spacer: bool,
}

impl Default for CellData {
    fn default() -> Self {
        Self::from_cell(&FrameCell::default())
    }
}

impl CellData {
    pub fn from_cell(cell: &FrameCell) -> Self {
        Self {
            ch: cell.ch,
            zero: cell.zero.clone(),
            fg: cell.fg,
            bg: cell.bg,
            fg_cached: cell.fg_cached,
            bg_cached: cell.bg_cached,
            bg_default: cell.bg_default,
            style: StyleData::from_style(&cell.style),
            wide: cell.wide,
            spacer: cell.spacer,
        }
    }

    pub fn into_cell(self) -> FrameCell {
        FrameCell {
            ch: self.ch,
            zero: self.zero,
            fg: self.fg,
            bg: self.bg,
            fg_cached: self.fg_cached,
            bg_cached: self.bg_cached,
            bg_default: self.bg_default,
            style: self.style.into_style(),
            wide: self.wide,
            spacer: self.spacer,
        }
    }
}

impl From<&FrameCell> for CellData {
    fn from(cell: &FrameCell) -> Self {
        Self::from_cell(cell)
    }
}

impl From<FrameCell> for CellData {
    fn from(cell: FrameCell) -> Self {
        Self::from_cell(&cell)
    }
}

impl From<CellData> for FrameCell {
    fn from(cell: CellData) -> Self {
        cell.into_cell()
    }
}

/// Every field of a [`Frame`] snapshot, as plain owned data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameData {
    pub cols: u16,
    pub rows: u16,
    pub cells: Vec<CellData>,
    pub wrapped_rows: Vec<bool>,
    pub cursor: Cursor,
    pub display_offset: usize,
    pub history_size: usize,
    pub modes: Modes,
    pub generation: u64,
    pub hyperlinks: Vec<(u32, Arc<str>)>,
    pub row_timestamps: Vec<Option<SystemTime>>,
}

impl FrameData {
    pub fn from_frame(frame: &Frame) -> Self {
        Self {
            cols: frame.cols,
            rows: frame.rows,
            cells: frame.cells.iter().map(CellData::from_cell).collect(),
            wrapped_rows: frame.wrapped_rows.clone(),
            cursor: frame.cursor,
            display_offset: frame.display_offset,
            history_size: frame.history_size,
            modes: frame.modes,
            generation: frame.generation,
            hyperlinks: frame.hyperlinks.clone(),
            row_timestamps: frame.row_timestamps.clone(),
        }
    }

    pub fn into_frame(self) -> Frame {
        Frame {
            cols: self.cols,
            rows: self.rows,
            cells: self.cells.into_iter().map(CellData::into_cell).collect(),
            wrapped_rows: self.wrapped_rows,
            cursor: self.cursor,
            display_offset: self.display_offset,
            history_size: self.history_size,
            modes: self.modes,
            generation: self.generation,
            hyperlinks: self.hyperlinks,
            row_timestamps: self.row_timestamps,
        }
    }
}

impl From<&Frame> for FrameData {
    fn from(frame: &Frame) -> Self {
        Self::from_frame(frame)
    }
}

impl From<Frame> for FrameData {
    fn from(frame: Frame) -> Self {
        Self::from_frame(&frame)
    }
}

impl From<FrameData> for Frame {
    fn from(data: FrameData) -> Self {
        data.into_frame()
    }
}

/// One changed cell inside a [`FrameDelta`], addressed by its flat grid index
/// (`row * cols + col`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellUpdate {
    pub index: usize,
    pub cell: CellData,
}

/// Minimal change between two [`Frame`] snapshots of equal dimensions.
///
/// A scalar field is present only when it actually changed; `cells` contains
/// only cells that differ. Construction comparisons use the child type
/// directly and never touch ANSI or a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameDelta {
    pub from_generation: u64,
    pub to_generation: u64,
    pub cells: Vec<CellUpdate>,
    pub wrapped_rows: Option<Vec<bool>>,
    pub cursor: Option<Cursor>,
    pub display_offset: Option<usize>,
    pub history_size: Option<usize>,
    pub modes: Option<Modes>,
    pub hyperlinks: Option<Vec<(u32, Arc<str>)>>,
    pub row_timestamps: Option<Vec<Option<SystemTime>>>,
}

impl FrameDelta {
    /// Compute the delta from `before` to `after`.
    ///
    /// Returns `None` when the grid dimensions changed: the caller must send a
    /// complete snapshot instead. For equal dimensions this always returns
    /// `Some`, with an empty `cells` list when nothing changed.
    pub fn diff(before: &Frame, after: &Frame) -> Option<Self> {
        if before.cols != after.cols || before.rows != after.rows {
            return None;
        }
        let mut cells = Vec::new();
        let cell_count = before.cells.len().max(after.cells.len());
        for index in 0..cell_count {
            match (before.cells.get(index), after.cells.get(index)) {
                (Some(old), Some(new)) if old == new => {}
                (_, Some(new)) => cells.push(CellUpdate {
                    index,
                    cell: CellData::from_cell(new),
                }),
                (_, None) => {}
            }
        }
        let wrapped_rows =
            (before.wrapped_rows != after.wrapped_rows).then(|| after.wrapped_rows.clone());
        let cursor = (before.cursor != after.cursor).then_some(after.cursor);
        let display_offset =
            (before.display_offset != after.display_offset).then_some(after.display_offset);
        let history_size =
            (before.history_size != after.history_size).then_some(after.history_size);
        let modes = (before.modes != after.modes).then_some(after.modes);
        let hyperlinks = (before.hyperlinks != after.hyperlinks).then(|| after.hyperlinks.clone());
        let row_timestamps =
            (before.row_timestamps != after.row_timestamps).then(|| after.row_timestamps.clone());
        Some(Self {
            from_generation: before.generation,
            to_generation: after.generation,
            cells,
            wrapped_rows,
            cursor,
            display_offset,
            history_size,
            modes,
            hyperlinks,
            row_timestamps,
        })
    }

    /// Whether applying this delta can change the frame. A generation bump
    /// alone counts as a change.
    pub fn has_changes(&self) -> bool {
        self.from_generation != self.to_generation
            || !self.cells.is_empty()
            || self.wrapped_rows.is_some()
            || self.cursor.is_some()
            || self.display_offset.is_some()
            || self.history_size.is_some()
            || self.modes.is_some()
            || self.hyperlinks.is_some()
            || self.row_timestamps.is_some()
    }

    /// Apply this delta to `frame` may be called only on a frame at
    /// `from_generation`.
    ///
    /// Every update is validated before anything is written, so a rejected
    /// delta leaves `frame` untouched. On success `frame.generation` becomes
    /// `to_generation`.
    pub fn apply(&self, frame: &mut Frame) -> Result<(), FrameDeltaError> {
        if self.from_generation != frame.generation {
            return Err(FrameDeltaError::GenerationMismatch {
                expected: self.from_generation,
                actual: frame.generation,
            });
        }
        let rows = frame.rows as usize;
        let cols = frame.cols as usize;
        let cell_count = rows * cols;
        if frame.cells.len() != cell_count {
            return Err(FrameDeltaError::CellCountMismatch {
                expected: cell_count,
                actual: frame.cells.len(),
            });
        }
        for update in &self.cells {
            if update.index >= cell_count {
                return Err(FrameDeltaError::CellIndexOutOfRange {
                    index: update.index,
                    cell_count,
                });
            }
        }
        if let Some(wrapped_rows) = &self.wrapped_rows
            && wrapped_rows.len() != rows
        {
            return Err(FrameDeltaError::RowCountMismatch {
                field: "wrapped_rows",
                expected: rows,
                actual: wrapped_rows.len(),
            });
        }
        if let Some(row_timestamps) = &self.row_timestamps
            && !row_timestamps.is_empty()
            && row_timestamps.len() != rows
        {
            // An empty list is how a frame records that line timestamps are
            // disabled; any other length must match the visible rows.
            return Err(FrameDeltaError::RowCountMismatch {
                field: "row_timestamps",
                expected: rows,
                actual: row_timestamps.len(),
            });
        }
        if let Some(hyperlinks) = &self.hyperlinks {
            for (index, _) in hyperlinks {
                if *index as usize >= cell_count {
                    return Err(FrameDeltaError::HyperlinkOutOfRange {
                        index: *index,
                        cell_count,
                    });
                }
            }
        }

        for update in &self.cells {
            frame.cells[update.index] = update.cell.clone().into_cell();
        }
        if let Some(wrapped_rows) = &self.wrapped_rows {
            frame.wrapped_rows = wrapped_rows.clone();
        }
        if let Some(cursor) = self.cursor {
            frame.cursor = cursor;
        }
        if let Some(display_offset) = self.display_offset {
            frame.display_offset = display_offset;
        }
        if let Some(history_size) = self.history_size {
            frame.history_size = history_size;
        }
        if let Some(modes) = self.modes {
            frame.modes = modes;
        }
        if let Some(hyperlinks) = &self.hyperlinks {
            frame.hyperlinks = hyperlinks.clone();
        }
        if let Some(row_timestamps) = &self.row_timestamps {
            frame.row_timestamps = row_timestamps.clone();
        }
        frame.generation = self.to_generation;
        Ok(())
    }
}

/// Why a [`FrameDelta`] could not be applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameDeltaError {
    GenerationMismatch {
        expected: u64,
        actual: u64,
    },
    CellCountMismatch {
        expected: usize,
        actual: usize,
    },
    CellIndexOutOfRange {
        index: usize,
        cell_count: usize,
    },
    RowCountMismatch {
        field: &'static str,
        expected: usize,
        actual: usize,
    },
    HyperlinkOutOfRange {
        index: u32,
        cell_count: usize,
    },
}

impl fmt::Display for FrameDeltaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GenerationMismatch { expected, actual } => write!(
                f,
                "delta starts at generation {expected} but the frame is at {actual}"
            ),
            Self::CellCountMismatch { expected, actual } => write!(
                f,
                "frame holds {actual} cells but its dimensions require {expected}"
            ),
            Self::CellIndexOutOfRange { index, cell_count } => write!(
                f,
                "cell index {index} is outside the {cell_count}-cell grid"
            ),
            Self::RowCountMismatch {
                field,
                expected,
                actual,
            } => write!(
                f,
                "{field} has {actual} entries but the frame has {expected} rows"
            ),
            Self::HyperlinkOutOfRange { index, cell_count } => write!(
                f,
                "hyperlink cell index {index} is outside the {cell_count}-cell grid"
            ),
        }
    }
}

impl std::error::Error for FrameDeltaError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Terminal;
    use std::time::Duration;

    fn sample_terminal() -> Terminal {
        let mut term = Terminal::new(8, 6, 100);
        // Row 0 soft-wraps: 10 columns overflow into row 1.
        term.feed(b"abcdefghijkl");
        // Row 1: wide character with its spacer.
        term.feed(b"\r\n");
        term.feed("中".as_bytes());
        // Row 2: combining mark, bold/italic/underline, truecolour fg/bg and
        // a cached underline colour.
        term.feed(b"\r\ne\xcc\x81");
        term.feed(b"\x1b[1;3;4;9;38;2;12;34;56;48;2;78;90;12;58:2::255:0:0mX");
        term.feed(b"\x1b[0m");
        // Row 3: OSC 8 hyperlink span.
        term.feed(b"\r\n\x1b]8;;https://example.com/a\x1b\\link\x1b]8;;\x1b\\");
        term.feed(b"\x1b[?25l\x1b[?2004h\x1b[?1000h");
        term
    }

    #[test]
    fn frame_data_round_trips_every_field_from_real_terminal_output() {
        let mut term = sample_terminal();
        let mut frame = term.frame();
        frame.row_timestamps = vec![
            Some(SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789)),
            None,
            Some(SystemTime::UNIX_EPOCH - Duration::new(5, 42)),
            Some(SystemTime::UNIX_EPOCH),
            None,
            None,
        ];
        // The terminal output exercised the special cell shapes.
        assert!(frame.cells.iter().any(|cell| cell.wide));
        assert!(frame.cells.iter().any(|cell| cell.spacer));
        assert!(
            frame
                .cells
                .iter()
                .any(|cell| cell.ch == 'e' && !cell.zero.is_empty())
        );
        assert!(frame.cells.iter().any(|cell| cell.fg_cached));
        assert!(frame.cells.iter().any(|cell| cell.bg_cached));
        assert!(
            frame
                .cells
                .iter()
                .any(|cell| cell.style.underline_color_cached)
        );
        assert!(!frame.hyperlinks.is_empty());
        assert!(frame.row_wraps(0));

        let data = FrameData::from_frame(&frame);
        let restored = data.clone().into_frame();

        assert!(frame.shows_same_picture(&restored));
        assert_eq!(restored.generation, frame.generation);
        assert_eq!(FrameData::from_frame(&restored), data);
        assert_eq!(restored.cursor, frame.cursor);
        assert_eq!(restored.modes, frame.modes);
        assert_eq!(restored.history_size, frame.history_size);
        assert_eq!(restored.display_offset, frame.display_offset);
        assert_eq!(restored.wrapped_rows, frame.wrapped_rows);
        assert_eq!(restored.hyperlinks, frame.hyperlinks);
        assert_eq!(restored.row_timestamps, frame.row_timestamps);

        // Private renderer cache markers survive the trip.
        let original_cells = &frame.cells;
        for (before, after) in original_cells.iter().zip(&restored.cells) {
            assert_eq!(before.fg_cached, after.fg_cached);
            assert_eq!(before.bg_cached, after.bg_cached);
            assert_eq!(before.bg_default, after.bg_default);
            assert_eq!(
                before.style.underline_color_cached,
                after.style.underline_color_cached
            );
        }
    }

    #[test]
    fn delta_reports_only_changed_cells_and_fields() {
        let mut term = Terminal::new(8, 3, 100);
        term.feed(b"hello");
        let before = term.frame();
        let mut after = before.clone();
        after.generation += 1;

        // Generation alone still yields Some with no cell or field updates,
        // and counts as a change.
        let delta = FrameDelta::diff(&before, &after).expect("same dimensions");
        assert!(delta.cells.is_empty());
        assert!(delta.wrapped_rows.is_none());
        assert!(delta.cursor.is_none());
        assert!(delta.display_offset.is_none());
        assert!(delta.history_size.is_none());
        assert!(delta.modes.is_none());
        assert!(delta.hyperlinks.is_none());
        assert!(delta.row_timestamps.is_none());
        assert_eq!(delta.from_generation, before.generation);
        assert_eq!(delta.to_generation, after.generation);
        assert!(delta.has_changes());

        // A single changed cell is the only cell update.
        after.cells[3].ch = 'y';
        let delta = FrameDelta::diff(&before, &after).unwrap();
        assert_eq!(delta.cells.len(), 1);
        assert_eq!(delta.cells[0].index, 3);
        assert_eq!(delta.cells[0].cell.ch, 'y');

        // Identical frames produce a no-op delta with no changes.
        let identical = FrameDelta::diff(&before, &before).unwrap();
        assert!(!identical.has_changes());
        assert!(identical.cells.is_empty());
    }

    #[test]
    fn delta_updates_cells_and_every_metadata_field() {
        let mut term = sample_terminal();
        let mut before = term.frame();
        before.row_timestamps = vec![Some(SystemTime::UNIX_EPOCH); 6];
        let mut after = before.clone();
        after.generation = before.generation + 7;

        after.cells[0].ch = 'Z';
        after.cells[0].fg_cached = true;
        after.cells[1].zero = Box::from(['\u{0301}', '\u{0327}']);
        after.cells[2].wide = true;
        after.cells[3].spacer = true;
        after.cells[4].bg_default = false;
        after.cells[5].style.underline_color_cached = true;
        after.wrapped_rows[2] = true;
        after.cursor.col = 5;
        after.cursor.row = 1;
        after.cursor.shape = crate::CursorShape::Beam;
        after.display_offset = 2;
        after.history_size = 40;
        after.modes.mouse_mode = crate::MouseMode::Drag;
        after.modes.kitty_keyboard = 3;
        after
            .hyperlinks
            .push((6, Arc::from("https://example.org/b")));
        after.row_timestamps = vec![
            None,
            Some(SystemTime::UNIX_EPOCH + Duration::new(9, 999_999_999)),
            Some(SystemTime::UNIX_EPOCH - Duration::new(1, 1)),
            Some(SystemTime::UNIX_EPOCH),
            None,
            None,
        ];

        let delta = FrameDelta::diff(&before, &after).expect("same dimensions");
        assert_eq!(delta.from_generation, before.generation);
        assert_eq!(delta.to_generation, after.generation);
        assert!(delta.has_changes());
        assert_eq!(delta.cells.len(), 6);
        assert_eq!(
            delta
                .cells
                .iter()
                .map(|update| update.index)
                .collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4, 5]
        );
        assert_eq!(delta.wrapped_rows.as_deref(), Some(&after.wrapped_rows[..]));
        assert_eq!(delta.cursor, Some(after.cursor));
        assert_eq!(delta.display_offset, Some(2));
        assert_eq!(delta.history_size, Some(40));
        assert_eq!(delta.modes, Some(after.modes));
        assert_eq!(delta.hyperlinks, Some(after.hyperlinks.clone()));
        assert_eq!(delta.row_timestamps, Some(after.row_timestamps.clone()));

        let mut applied = before.clone();
        delta.apply(&mut applied).unwrap();
        assert!(applied.shows_same_picture(&after));
        assert_eq!(applied.generation, after.generation);
        assert_eq!(
            FrameData::from_frame(&applied),
            FrameData::from_frame(&after)
        );

        // The same delta applied a second time is rejected: the generation is
        // no longer the delta's base.
        let error = delta.apply(&mut applied).unwrap_err();
        assert!(matches!(error, FrameDeltaError::GenerationMismatch { .. }));
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn delta_clearing_row_timestamps_is_accepted() {
        let mut before = Frame::empty(4, 2);
        before.row_timestamps = vec![Some(SystemTime::UNIX_EPOCH); 2];
        let mut after = before.clone();
        after.generation += 1;
        after.row_timestamps.clear();

        let delta = FrameDelta::diff(&before, &after).unwrap();
        assert_eq!(delta.row_timestamps, Some(Vec::new()));
        let mut applied = before.clone();
        delta.apply(&mut applied).unwrap();
        assert!(applied.row_timestamps.is_empty());
        assert!(applied.shows_same_picture(&after));
    }

    #[test]
    fn delta_between_successive_real_frames_applies_to_the_target_picture() {
        let mut term = Terminal::new(12, 4, 100);
        term.feed(b"first line\r\nsecond");
        let before = term.frame();
        term.feed(b"\r\x1b[2Kupdated");
        term.feed("\r\n中e\u{0301}".as_bytes());
        term.feed(b"\x1b[?1002h");
        let after = term.frame();
        assert_ne!(before.generation, after.generation);

        let delta = FrameDelta::diff(&before, &after).expect("same dimensions");
        assert!(delta.has_changes());
        assert!(!delta.cells.is_empty());
        assert!(delta.modes.is_some());

        let mut applied = before.clone();
        delta.apply(&mut applied).unwrap();
        assert!(applied.shows_same_picture(&after));
        assert_eq!(applied.generation, after.generation);
        assert_eq!(
            FrameData::from_frame(&applied),
            FrameData::from_frame(&after)
        );
    }

    #[test]
    fn resize_requires_a_full_snapshot() {
        let before = Frame::empty(6, 3);
        let mut after = Frame::empty(6, 4);
        after.generation = 1;
        assert!(FrameDelta::diff(&before, &after).is_none());

        let mut wider = Frame::empty(7, 3);
        wider.generation = 1;
        assert!(FrameDelta::diff(&before, &wider).is_none());
    }

    #[test]
    fn apply_rejects_invalid_generation_indices_and_dimensions() {
        fn assert_error<E: std::error::Error>() {}
        assert_error::<FrameDeltaError>();

        let before = Frame::empty(4, 2);
        let mut target = before.clone();
        target.generation = 9;
        let mut delta = FrameDelta::diff(&before, &target).unwrap();
        delta.cells.push(CellUpdate {
            index: 0,
            cell: CellData::default(),
        });

        // Wrong base generation.
        let mut frame = before.clone();
        frame.generation = 3;
        let error = delta.apply(&mut frame).unwrap_err();
        assert!(matches!(
            error,
            FrameDeltaError::GenerationMismatch {
                expected: 0,
                actual: 3
            }
        ));
        assert!(frame.shows_same_picture(&before));
        assert_eq!(frame.generation, 3);

        // Out-of-range cell index (grid has 8 cells).
        let mut frame = before.clone();
        let mut out_of_range = delta.clone();
        out_of_range.cells[0].index = 8;
        let error = out_of_range.apply(&mut frame).unwrap_err();
        assert!(matches!(
            error,
            FrameDeltaError::CellIndexOutOfRange {
                index: 8,
                cell_count: 8
            }
        ));
        assert!(frame.shows_same_picture(&before));
        assert_eq!(frame.generation, before.generation);

        // Framed cells that no longer match the declared dimensions.
        let mut malformed = before.clone();
        malformed.cells.truncate(5);
        let error = delta.apply(&mut malformed).unwrap_err();
        assert!(matches!(
            error,
            FrameDeltaError::CellCountMismatch {
                expected: 8,
                actual: 5
            }
        ));
        assert_eq!(malformed.cells.len(), 5);
        assert_eq!(malformed.generation, before.generation);

        // Row-count mismatch for wrapped_rows.
        let mut frame = before.clone();
        let mut bad_rows = delta.clone();
        bad_rows.wrapped_rows = Some(vec![false; 3]);
        let error = bad_rows.apply(&mut frame).unwrap_err();
        assert!(matches!(
            error,
            FrameDeltaError::RowCountMismatch {
                field: "wrapped_rows",
                expected: 2,
                actual: 3
            }
        ));

        // Row-count mismatch for row_timestamps.
        bad_rows.wrapped_rows = None;
        bad_rows.row_timestamps = Some(vec![None; 1]);
        let error = bad_rows.apply(&mut frame).unwrap_err();
        assert!(matches!(
            error,
            FrameDeltaError::RowCountMismatch {
                field: "row_timestamps",
                expected: 2,
                actual: 1
            }
        ));

        // Hyperlink cell index outside the grid.
        bad_rows.row_timestamps = None;
        bad_rows.hyperlinks = Some(vec![(8, Arc::from("https://example.com"))]);
        let error = bad_rows.apply(&mut frame).unwrap_err();
        assert!(matches!(
            error,
            FrameDeltaError::HyperlinkOutOfRange {
                index: 8,
                cell_count: 8
            }
        ));
        assert!(frame.shows_same_picture(&before));
        assert_eq!(frame.generation, before.generation);
    }
}
