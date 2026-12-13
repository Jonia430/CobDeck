//! The shared terminal widget and frame renderer live in `cob-term-gpui`, so both
//! desktop shells use the same shaping and paint cache. Re-exported here to
//! keep the 0.x module path.

// Keep the historical renderer surface available through `ui::terminal`.
#[allow(unused_imports)]
pub use cob_term_gpui::{
    MIN_SCROLLBAR_THUMB, Prepaint, ScrollbarBase, Selection, TerminalElement, TerminalPaintCache,
    caret_move, copyable_selection_text, grid_size, link_at, logical_line_bounds,
    match_scroll_offset, metrics, pane_is_measurable, scrollbar_hit, scrollbar_offset,
    scrollbar_thumb, selected_text, selection_for_click, selection_for_match, selection_spans_text,
    word_bounds,
};
