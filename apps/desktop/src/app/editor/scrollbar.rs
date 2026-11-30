use super::*;

const SCROLLBAR_VERTICAL_LANE_WIDTH: f32 = 20.0;
const SCROLLBAR_HORIZONTAL_HIT_HEIGHT: f32 = 12.0;
const SCROLLBAR_VERTICAL_THUMB_WIDTH: f32 = 8.0;
const SCROLLBAR_VERTICAL_ACTIVE_THUMB_WIDTH: f32 = 10.0;
const SCROLLBAR_HORIZONTAL_THICKNESS: f32 = 6.0;
const SCROLLBAR_HORIZONTAL_ACTIVE_THICKNESS: f32 = 8.0;
const SCROLLBAR_MARK_WIDTH: f32 = 5.0;
const SCROLLBAR_MIN_THUMB_HEIGHT: f32 = 24.0;
const SCROLLBAR_MIN_MARK_HEIGHT: f32 = 3.0;
const MAX_SCROLLBAR_MARKS: usize = 384;
const SCROLLBAR_ACTIVITY_HOLD: Duration = Duration::from_millis(650);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ScrollbarMarkKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ScrollbarMark {
    start: f32,
    end: f32,
    kind: ScrollbarMarkKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ScrollbarMetrics {
    track_origin: f32,
    track_extent: f32,
    max_offset: f32,
    thumb_origin: f32,
    thumb_extent: f32,
    scrollable: bool,
}

struct ScrollbarPaint {
    thumb: Option<(Bounds<Pixels>, u32)>,
    marks: Vec<(Bounds<Pixels>, u32)>,
}

fn scrollbar_metrics(
    handle: &UniformListScrollHandle,
    track: Bounds<Pixels>,
    axis: EditorScrollbarAxis,
    min_thumb_height: Pixels,
) -> Option<ScrollbarMetrics> {
    let state = handle.0.borrow();
    let item_size = state.last_item_size?;
    let (content, viewport, outer, offset) = match axis {
        EditorScrollbarAxis::Vertical => (
            f32::from(item_size.contents.height),
            f32::from(item_size.item.height),
            f32::from(track.size.height),
            -f32::from(state.base_handle.offset().y),
        ),
        EditorScrollbarAxis::Horizontal => (
            f32::from(item_size.contents.width),
            f32::from(item_size.item.width),
            f32::from(track.size.width),
            -f32::from(state.base_handle.offset().x),
        ),
    };
    if content <= 0.0 || viewport <= 0.0 || outer <= 0.0 {
        return None;
    }
    // `uniform_list` applies its padding outside the viewport dimensions it
    // reports in `item`. Keep the thumb and markers inside that measured
    // viewport instead of treating the overlay's padded box as the track.
    let track_origin = ((outer - viewport) * 0.5).max(0.0);
    let track_extent = viewport.min(outer - track_origin);
    let max_offset = (content - track_extent).max(0.0);
    if max_offset <= 0.5 {
        return Some(ScrollbarMetrics {
            track_origin,
            track_extent,
            max_offset: 0.0,
            thumb_origin: 0.0,
            thumb_extent: track_extent,
            scrollable: false,
        });
    }
    let offset = offset.clamp(0.0, max_offset);
    let thumb_extent = (track_extent * track_extent / content)
        .max(f32::from(min_thumb_height))
        .min(track_extent);
    let thumb_origin = offset / max_offset * (track_extent - thumb_extent);
    Some(ScrollbarMetrics {
        track_origin,
        track_extent,
        max_offset,
        thumb_origin,
        thumb_extent,
        scrollable: true,
    })
}

fn diff_horizontal_metrics(
    view: &Rc<RefCell<DiffView>>,
    track: Bounds<Pixels>,
    char_width: f32,
    ui_scale: f32,
    min_thumb_extent: Pixels,
) -> Option<ScrollbarMetrics> {
    let track_extent = f32::from(track.size.width);
    if track_extent <= 0.0 || char_width <= 0.0 {
        return None;
    }
    let gutter = 38.0 * ui_scale;
    let split = 24.0 * ui_scale;
    let text_viewport = ((track_extent - split) * 0.5 - gutter).max(char_width);
    let (max_columns, offset) = {
        let view = view.borrow();
        (view.max_columns, view.h_scroll)
    };
    let content = (max_columns as f32 * char_width + 10.0 * ui_scale).max(text_viewport);
    let max_offset = (content - text_viewport).max(0.0);
    if max_offset <= 0.5 {
        return Some(ScrollbarMetrics {
            track_origin: 0.0,
            track_extent,
            max_offset: 0.0,
            thumb_origin: 0.0,
            thumb_extent: track_extent,
            scrollable: false,
        });
    }
    let thumb_extent = (text_viewport / content * track_extent)
        .max(f32::from(min_thumb_extent))
        .min(track_extent);
    let thumb_origin = offset.clamp(0.0, max_offset) / max_offset * (track_extent - thumb_extent);
    Some(ScrollbarMetrics {
        track_origin: 0.0,
        track_extent,
        max_offset,
        thumb_origin,
        thumb_extent,
        scrollable: true,
    })
}

fn scrollbar_offset_for_pointer(
    pointer_y: f32,
    track_top: f32,
    track_height: f32,
    thumb_height: f32,
    grab: f32,
    max_offset: f32,
) -> f32 {
    let travel = (track_height - thumb_height).max(0.0);
    if travel <= 0.0 || max_offset <= 0.0 {
        return 0.0;
    }
    ((pointer_y - track_top - grab) / travel * max_offset).clamp(0.0, max_offset)
}

fn wheel_scroll_delta(event: &gpui::ScrollEvent, line_height: Pixels) -> (f32, f32) {
    let delta = event.delta.pixel_delta(line_height);
    if event.modifiers.shift {
        (f32::from(delta.x) + f32::from(delta.y), 0.0)
    } else {
        (f32::from(delta.x), f32::from(delta.y))
    }
}

fn push_merged_mark(marks: &mut Vec<ScrollbarMark>, start: f32, end: f32, kind: ScrollbarMarkKind) {
    if start >= end {
        return;
    }
    if let Some(last) = marks.last_mut()
        && last.kind == kind
        && start <= last.end + f32::EPSILON
    {
        last.end = last.end.max(end);
        return;
    }
    marks.push(ScrollbarMark { start, end, kind });
}

fn capped_marks(marks: Vec<ScrollbarMark>) -> Vec<ScrollbarMark> {
    if marks.len() <= MAX_SCROLLBAR_MARKS {
        return marks;
    }
    let chunk_size = marks.len().div_ceil(MAX_SCROLLBAR_MARKS);
    marks
        .chunks(chunk_size)
        .filter_map(|chunk| {
            let first = chunk.first()?;
            let last = chunk.last()?;
            Some(ScrollbarMark {
                start: first.start,
                end: last.end,
                kind: chunk.iter().map(|mark| mark.kind).max()?,
            })
        })
        .collect()
}

fn quick_diff_scrollbar_marks(changes: &[QuickDiffMark], line_count: usize) -> Vec<ScrollbarMark> {
    if line_count == 0 {
        return Vec::new();
    }
    let mut marks = Vec::new();
    for change in changes {
        if change.line == 0 || change.line > line_count {
            continue;
        }
        let kind = match change.kind {
            QuickDiffKind::Added => ScrollbarMarkKind::Added,
            QuickDiffKind::Modified => ScrollbarMarkKind::Modified,
            QuickDiffKind::Deleted => ScrollbarMarkKind::Deleted,
        };
        let start = (change.line - 1) as f32 / line_count as f32;
        let end = change.line as f32 / line_count as f32;
        push_merged_mark(&mut marks, start, end, kind);
    }
    capped_marks(marks)
}

fn diff_scrollbar_marks(rows: &[DiffListRow], diff: &FileDiff) -> Vec<ScrollbarMark> {
    let row_count = rows.len();
    if row_count == 0 {
        return Vec::new();
    }
    let mut marks = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let DiffListRow::Line { row_index, .. } = row else {
            continue;
        };
        let Some(row) = diff.rows.get(*row_index) else {
            continue;
        };
        let kind = match row.kind {
            DiffRowKind::Added => ScrollbarMarkKind::Added,
            DiffRowKind::Removed => ScrollbarMarkKind::Deleted,
            DiffRowKind::Modified => ScrollbarMarkKind::Modified,
            DiffRowKind::Context => continue,
        };
        let start = index as f32 / row_count as f32;
        let end = (index + 1) as f32 / row_count as f32;
        push_merged_mark(&mut marks, start, end, kind);
    }
    capped_marks(marks)
}

fn marker_color(theme: &theme::ThemeSnapshot, kind: ScrollbarMarkKind) -> u32 {
    match kind {
        ScrollbarMarkKind::Added => theme.success_text,
        ScrollbarMarkKind::Modified => theme.warn,
        ScrollbarMarkKind::Deleted => theme.danger,
    }
}

impl CobDeckApp {
    /// Reveal the thumb for an axis whenever that axis's real offset changes.
    /// Observing the offsets here covers every input path, including wheel
    /// scrolling, scrollbar drags, navigation, and horizontal text-selection
    /// autoscroll, without each caller having to remember to reveal the bar.
    pub(in crate::app) fn sync_editor_scrollbar_activity(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.active_file().map(|file| {
            if file.diff.is_some() {
                EditorScrollbarTarget::Diff
            } else {
                EditorScrollbarTarget::Editor
            }
        }) else {
            self.editor_scrollbar_observed = None;
            return;
        };
        let handle = self.scrollbar_handle(target);
        let state = handle.0.borrow();
        let offset = state.base_handle.offset();
        let vertical = f32::from(offset.y);
        drop(state);
        let horizontal = if target == EditorScrollbarTarget::Diff {
            self.active_file()
                .and_then(|file| file.diff.as_ref())
                .map_or(0.0, |view| view.borrow().h_scroll)
        } else {
            f32::from(offset.x)
        };
        let next = (target, horizontal, vertical);
        let previous = self.editor_scrollbar_observed.replace(next);
        let Some((previous_target, previous_horizontal, previous_vertical)) = previous else {
            return;
        };
        if previous_target != target {
            return;
        }
        if horizontal != previous_horizontal {
            self.reveal_editor_scrollbar_activity(EditorScrollbarAxis::Horizontal, cx);
        }
        if vertical != previous_vertical {
            self.reveal_editor_scrollbar_activity(EditorScrollbarAxis::Vertical, cx);
        }
    }

    fn reveal_editor_scrollbar_activity(
        &mut self,
        axis: EditorScrollbarAxis,
        cx: &mut Context<Self>,
    ) {
        let generation = match axis {
            EditorScrollbarAxis::Vertical => {
                self.editor_scrollbar_vertical_generation =
                    self.editor_scrollbar_vertical_generation.wrapping_add(1);
                self.editor_scrollbar_vertical_generation
            }
            EditorScrollbarAxis::Horizontal => {
                self.editor_scrollbar_horizontal_generation =
                    self.editor_scrollbar_horizontal_generation.wrapping_add(1);
                self.editor_scrollbar_horizontal_generation
            }
        };
        self.scrollbar_base_mut(axis).set_active(true);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(SCROLLBAR_ACTIVITY_HOLD)
                .await;
            let _ = this.update(cx, |this, cx| {
                let current = match axis {
                    EditorScrollbarAxis::Vertical => this.editor_scrollbar_vertical_generation,
                    EditorScrollbarAxis::Horizontal => this.editor_scrollbar_horizontal_generation,
                };
                if current == generation && this.scrollbar_base_mut(axis).set_active(false) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn scrollbar_handle(&self, target: EditorScrollbarTarget) -> &UniformListScrollHandle {
        match target {
            EditorScrollbarTarget::Editor => &self.editor_lines_scroll,
            EditorScrollbarTarget::Diff => &self.diff_scroll,
        }
    }

    fn scrollbar_base(&self, axis: EditorScrollbarAxis) -> ScrollbarBase {
        match axis {
            EditorScrollbarAxis::Vertical => self.editor_scrollbar_vertical,
            EditorScrollbarAxis::Horizontal => self.editor_scrollbar_horizontal,
        }
    }

    fn scrollbar_base_mut(&mut self, axis: EditorScrollbarAxis) -> &mut ScrollbarBase {
        match axis {
            EditorScrollbarAxis::Vertical => &mut self.editor_scrollbar_vertical,
            EditorScrollbarAxis::Horizontal => &mut self.editor_scrollbar_horizontal,
        }
    }

    fn scrollbar_track_bounds(&self, target: EditorScrollbarTarget) -> Bounds<Pixels> {
        self.scrollbar_handle(target)
            .0
            .borrow()
            .base_handle
            .bounds()
    }

    fn scrollbar_metrics_for(
        &self,
        target: EditorScrollbarTarget,
        axis: EditorScrollbarAxis,
    ) -> Option<(Bounds<Pixels>, ScrollbarMetrics)> {
        let bounds = self.scrollbar_track_bounds(target);
        let metrics =
            if target == EditorScrollbarTarget::Diff && axis == EditorScrollbarAxis::Horizontal {
                diff_horizontal_metrics(
                    self.active_file()?.diff.as_ref()?,
                    bounds,
                    self.editor_char_width,
                    self.ui_scale(),
                    self.ui_px(SCROLLBAR_MIN_THUMB_HEIGHT),
                )?
            } else {
                scrollbar_metrics(
                    self.scrollbar_handle(target),
                    bounds,
                    axis,
                    self.ui_px(SCROLLBAR_MIN_THUMB_HEIGHT),
                )?
            };
        Some((bounds, metrics))
    }

    fn pointer_over_scrollbar(
        &self,
        target: EditorScrollbarTarget,
        axis: EditorScrollbarAxis,
        position: Point<Pixels>,
    ) -> bool {
        let bounds = self.scrollbar_track_bounds(target);
        if !bounds.contains(&position) {
            return false;
        }
        match axis {
            EditorScrollbarAxis::Vertical => {
                f32::from(position.x)
                    >= f32::from(bounds.right())
                        - f32::from(self.ui_px(SCROLLBAR_VERTICAL_LANE_WIDTH))
            }
            EditorScrollbarAxis::Horizontal => {
                f32::from(position.y)
                    >= f32::from(bounds.bottom())
                        - f32::from(self.ui_px(SCROLLBAR_HORIZONTAL_HIT_HEIGHT))
            }
        }
    }

    fn pointer_over_active_scrollbar(&self, position: Point<Pixels>) -> bool {
        self.editor_scrollbar_drag
            .is_some_and(|drag| self.pointer_over_scrollbar(drag.target, drag.axis, position))
    }

    fn scroll_editor_scrollbar_to(
        &self,
        target: EditorScrollbarTarget,
        axis: EditorScrollbarAxis,
        pointer: f32,
        grab: f32,
        cx: &mut Context<Self>,
    ) {
        let Some((bounds, metrics)) = self.scrollbar_metrics_for(target, axis) else {
            return;
        };
        if !metrics.scrollable {
            return;
        }
        let track_origin = match axis {
            EditorScrollbarAxis::Vertical => f32::from(bounds.origin.y) + metrics.track_origin,
            EditorScrollbarAxis::Horizontal => f32::from(bounds.origin.x) + metrics.track_origin,
        };
        let next = scrollbar_offset_for_pointer(
            pointer,
            track_origin,
            metrics.track_extent,
            metrics.thumb_extent,
            grab,
            metrics.max_offset,
        );
        if target == EditorScrollbarTarget::Diff && axis == EditorScrollbarAxis::Horizontal {
            let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
                return;
            };
            let mut view = view.borrow_mut();
            if (view.h_scroll - next).abs() < 0.01 {
                return;
            }
            view.h_scroll = next;
            drop(view);
            cx.notify();
            return;
        }
        let handle = self.scrollbar_handle(target);
        let state = handle.0.borrow();
        let current = state.base_handle.offset();
        let current_axis = match axis {
            EditorScrollbarAxis::Vertical => f32::from(current.y),
            EditorScrollbarAxis::Horizontal => f32::from(current.x),
        };
        if (current_axis + next).abs() < 0.01 {
            return;
        }
        let offset = match axis {
            EditorScrollbarAxis::Vertical => Point {
                x: current.x,
                y: px(-next),
            },
            EditorScrollbarAxis::Horizontal => Point {
                x: px(-next),
                y: current.y,
            },
        };
        state.base_handle.set_offset(offset);
        drop(state);
        cx.notify();
    }

    pub(super) fn diff_h_scroll_limit(&self) -> Option<f32> {
        let view = self.active_file().and_then(|file| file.diff.as_ref())?;
        let bounds = self.scrollbar_track_bounds(EditorScrollbarTarget::Diff);
        diff_horizontal_metrics(
            view,
            bounds,
            self.editor_char_width,
            self.ui_scale(),
            self.ui_px(SCROLLBAR_MIN_THUMB_HEIGHT),
        )
        .map(|metrics| metrics.max_offset)
    }

    pub(super) fn editor_scrollbar_mouse_down(
        &mut self,
        target: EditorScrollbarTarget,
        axis: EditorScrollbarAxis,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((bounds, metrics)) = self.scrollbar_metrics_for(target, axis) else {
            window.focus(&self.editor_focus, cx);
            self.focus_editor_pending = false;
            cx.stop_propagation();
            return;
        };
        window.focus(&self.editor_focus, cx);
        self.focus_editor_pending = false;
        cx.stop_propagation();
        if !metrics.scrollable {
            return;
        }
        let pointer = match axis {
            EditorScrollbarAxis::Vertical => f32::from(event.position.y),
            EditorScrollbarAxis::Horizontal => f32::from(event.position.x),
        };
        let viewport_origin = match axis {
            EditorScrollbarAxis::Vertical => f32::from(bounds.origin.y),
            EditorScrollbarAxis::Horizontal => f32::from(bounds.origin.x),
        };
        let thumb_origin = viewport_origin + metrics.track_origin + metrics.thumb_origin;
        let thumb_end = thumb_origin + metrics.thumb_extent;
        let grab = if (thumb_origin..=thumb_end).contains(&pointer) {
            pointer - thumb_origin
        } else {
            metrics.thumb_extent * 0.5
        };
        self.editor_scrollbar_drag = Some(EditorScrollbarDrag { target, axis, grab });
        self.scrollbar_base_mut(axis).set_dragging(true);
        self.scroll_editor_scrollbar_to(target, axis, pointer, grab, cx);
        cx.notify();
    }

    pub(super) fn editor_scrollbar_mouse_move(
        &mut self,
        target: EditorScrollbarTarget,
        axis: EditorScrollbarAxis,
        event: &gpui::MouseMoveEvent,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.editor_scrollbar_drag else {
            return;
        };
        if drag.target != target
            || drag.axis != axis
            || event.pressed_button != Some(MouseButton::Left)
        {
            return;
        }
        let pointer = match axis {
            EditorScrollbarAxis::Vertical => f32::from(event.position.y),
            EditorScrollbarAxis::Horizontal => f32::from(event.position.x),
        };
        self.scroll_editor_scrollbar_to(target, axis, pointer, drag.grab, cx);
        cx.stop_propagation();
    }

    pub(super) fn editor_scrollbar_mouse_up(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.editor_scrollbar_drag.take() else {
            return;
        };
        self.scrollbar_base_mut(drag.axis).set_dragging(false);
        cx.notify();
    }

    pub(super) fn editor_mouse_wheel(&mut self, event: &gpui::ScrollEvent, cx: &mut Context<Self>) {
        let (delta_x, delta_y) = wheel_scroll_delta(event, px(self.editor_line_height));
        if delta_x == 0.0 && delta_y == 0.0 {
            return;
        }
        let handle = &self.editor_lines_scroll;
        let state = handle.0.borrow();
        let current = state.base_handle.offset();
        let max = state.base_handle.max_offset();
        let next = Point {
            x: px((f32::from(current.x) + delta_x).clamp(-f32::from(max.x), 0.0)),
            y: px((f32::from(current.y) + delta_y).clamp(-f32::from(max.y), 0.0)),
        };
        let changed = next != current;
        if changed {
            state.base_handle.set_offset(next);
        }
        drop(state);
        if changed {
            cx.notify();
        }
        cx.stop_propagation();
    }

    pub(super) fn diff_mouse_wheel(&mut self, event: &gpui::ScrollEvent, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(self.editor_line_height));
        let delta_x = f32::from(delta.x);
        let delta_y = f32::from(delta.y);
        if delta_x == 0.0 && delta_y == 0.0 {
            return;
        }
        let horizontal = event.modifiers.shift || delta_x.abs() > delta_y.abs();
        if horizontal {
            self.scroll_diff_horizontally(event, delta_x, delta_y, cx);
        } else {
            let handle = &self.diff_scroll;
            let state = handle.0.borrow();
            let current = state.base_handle.offset();
            let max = state.base_handle.max_offset();
            let next = px((f32::from(current.y) + delta_y).clamp(-f32::from(max.y), 0.0));
            if next != current.y {
                state.base_handle.set_offset(Point {
                    x: current.x,
                    y: next,
                });
                drop(state);
                cx.notify();
            }
        }
        cx.stop_propagation();
    }

    pub(super) fn diff_horizontal_mouse_wheel(
        &mut self,
        event: &gpui::ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delta = event.delta.pixel_delta(px(self.editor_line_height));
        let delta_x = f32::from(delta.x);
        let delta_y = f32::from(delta.y);
        if !event.modifiers.shift && delta_x.abs() <= delta_y.abs() {
            return;
        }
        self.scroll_diff_horizontally(event, delta_x, delta_y, cx);
        cx.stop_propagation();
    }

    fn scroll_diff_horizontally(
        &mut self,
        event: &gpui::ScrollEvent,
        delta_x: f32,
        delta_y: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.active_file().and_then(|file| file.diff.clone()) else {
            return;
        };
        let max = self.diff_h_scroll_limit().unwrap_or(0.0);
        let mut view = view.borrow_mut();
        let delta = if event.modifiers.shift {
            delta_y
        } else {
            -delta_x
        };
        let next = (view.h_scroll + delta).clamp(0.0, max);
        if next != view.h_scroll {
            view.h_scroll = next;
            drop(view);
            cx.notify();
        }
    }

    pub(super) fn drag_editor_scrollbar_outside(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.editor_scrollbar_drag else {
            return;
        };
        if self.pointer_over_scrollbar(drag.target, drag.axis, position) {
            return;
        }
        let pointer = match drag.axis {
            EditorScrollbarAxis::Vertical => f32::from(position.y),
            EditorScrollbarAxis::Horizontal => f32::from(position.x),
        };
        self.scroll_editor_scrollbar_to(drag.target, drag.axis, pointer, drag.grab, cx);
    }

    pub(super) fn render_editor_scrollbar(
        &self,
        target: EditorScrollbarTarget,
        axis: EditorScrollbarAxis,
        marks: Vec<ScrollbarMark>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dragging = self
            .editor_scrollbar_drag
            .is_some_and(|drag| drag.target == target && drag.axis == axis);
        let visible = self.scrollbar_base(axis).is_visible();
        let handle = self.scrollbar_handle(target).clone();
        let paint_handle = handle.clone();
        let diff_view =
            if target == EditorScrollbarTarget::Diff && axis == EditorScrollbarAxis::Horizontal {
                self.active_file().and_then(|file| file.diff.clone())
            } else {
                None
            };
        let char_width = self.editor_char_width;
        let ui_scale = self.ui_scale();
        let theme = self.theme.clone();
        let paint_theme = theme.clone();
        let entity = cx.entity();
        let move_entity = entity.clone();
        let up_entity = entity;
        let min_thumb_height = self.ui_px(SCROLLBAR_MIN_THUMB_HEIGHT);
        let vertical_lane_width = self.ui_px(SCROLLBAR_VERTICAL_LANE_WIDTH);
        let horizontal_hit_height = self.ui_px(SCROLLBAR_HORIZONTAL_HIT_HEIGHT);
        let vertical_thumb_width = self.ui_px(SCROLLBAR_VERTICAL_THUMB_WIDTH);
        let vertical_active_thumb_width = self.ui_px(SCROLLBAR_VERTICAL_ACTIVE_THUMB_WIDTH);
        let horizontal_thickness = self.ui_px(SCROLLBAR_HORIZONTAL_THICKNESS);
        let horizontal_active_thickness = self.ui_px(SCROLLBAR_HORIZONTAL_ACTIVE_THICKNESS);
        let mark_width = self.ui_px(SCROLLBAR_MARK_WIDTH);
        let min_mark_height = self.ui_px(SCROLLBAR_MIN_MARK_HEIGHT);
        let marker_inset = self.ui_px((SCROLLBAR_VERTICAL_LANE_WIDTH - SCROLLBAR_MARK_WIDTH) * 0.5);
        let thumb_inset = self.ui_px(2.0);
        let id = match (target, axis) {
            (EditorScrollbarTarget::Editor, EditorScrollbarAxis::Vertical) => {
                "editor-overview-scrollbar"
            }
            (EditorScrollbarTarget::Editor, EditorScrollbarAxis::Horizontal) => {
                "editor-horizontal-scrollbar"
            }
            (EditorScrollbarTarget::Diff, EditorScrollbarAxis::Vertical) => {
                "diff-overview-scrollbar"
            }
            (EditorScrollbarTarget::Diff, EditorScrollbarAxis::Horizontal) => {
                "diff-horizontal-scrollbar"
            }
        };

        let canvas = canvas(
            move |bounds, _window, _cx| {
                let metrics = if let Some(view) = diff_view.as_ref() {
                    diff_horizontal_metrics(view, bounds, char_width, ui_scale, min_thumb_height)
                } else {
                    scrollbar_metrics(&paint_handle, bounds, axis, min_thumb_height)
                };
                let Some(metrics) = metrics else {
                    return ScrollbarPaint {
                        thumb: None,
                        marks: Vec::new(),
                    };
                };
                let track_extent = metrics.track_extent;
                let thumb = (visible && metrics.scrollable).then(|| {
                    let thickness = match (axis, dragging) {
                        (EditorScrollbarAxis::Vertical, true) => vertical_active_thumb_width,
                        (EditorScrollbarAxis::Vertical, false) => vertical_thumb_width,
                        (EditorScrollbarAxis::Horizontal, true) => horizontal_active_thickness,
                        (EditorScrollbarAxis::Horizontal, false) => horizontal_thickness,
                    };
                    let rect = match axis {
                        EditorScrollbarAxis::Vertical => Bounds::new(
                            Point {
                                x: bounds.right() - thickness - thumb_inset,
                                y: bounds.origin.y
                                    + px(metrics.track_origin + metrics.thumb_origin),
                            },
                            Size {
                                width: thickness,
                                height: px(metrics.thumb_extent),
                            },
                        ),
                        EditorScrollbarAxis::Horizontal => Bounds::new(
                            Point {
                                x: bounds.origin.x
                                    + px(metrics.track_origin + metrics.thumb_origin),
                                y: bounds.bottom() - thickness - thumb_inset,
                            },
                            Size {
                                width: px(metrics.thumb_extent),
                                height: thickness,
                            },
                        ),
                    };
                    let color = if dragging { theme.muted } else { theme.faint };
                    (rect, color)
                });
                // Diff and quick-diff marks are navigation metadata rather
                // than part of the interactive scrollbar. Keep them visible
                // while the track and thumb wait for hover.
                let marks = if axis == EditorScrollbarAxis::Vertical {
                    marks
                        .into_iter()
                        .map(|mark| {
                            let desired = (mark.end - mark.start) * track_extent;
                            let height = px(desired.max(f32::from(min_mark_height)));
                            let top = (mark.start * track_extent)
                                .min((track_extent - f32::from(height)).max(0.0));
                            let rect = Bounds::new(
                                Point {
                                    x: bounds.right() - mark_width - marker_inset,
                                    y: bounds.origin.y + px(metrics.track_origin + top),
                                },
                                Size {
                                    width: mark_width,
                                    height,
                                },
                            );
                            (rect, marker_color(&theme, mark.kind))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                ScrollbarPaint { thumb, marks }
            },
            move |bounds, paint, window, _cx| {
                if visible && axis == EditorScrollbarAxis::Vertical {
                    let alpha = if dragging { 0x3c } else { 0x28 };
                    window.paint_quad(
                        gpui::fill(
                            bounds,
                            Hsla::from(paint_theme.translucent(paint_theme.panel_alt, alpha)),
                        )
                        .corner_radii(px(2.0)),
                    );
                }
                if let Some((thumb, color)) = paint.thumb {
                    window.paint_quad(gpui::fill(thumb, rgba(color)).corner_radii(px(1.0)));
                }
                for (mark, color) in paint.marks {
                    window.paint_quad(gpui::fill(mark, rgba(color)).corner_radii(px(1.0)));
                }
                if !dragging {
                    return;
                }
                window.on_mouse_event({
                    let entity = move_entity.clone();
                    move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                        if phase != gpui::DispatchPhase::Bubble {
                            return;
                        }
                        let position = event.position;
                        entity.update(cx, |this, cx| {
                            this.drag_editor_scrollbar_outside(position, cx);
                        });
                    }
                });
                window.on_mouse_event({
                    let entity = up_entity.clone();
                    move |event: &gpui::MouseUpEvent, phase, _, cx| {
                        if phase != gpui::DispatchPhase::Bubble {
                            return;
                        }
                        let position = event.position;
                        entity.update(cx, |this, cx| {
                            if !this.pointer_over_active_scrollbar(position) {
                                this.editor_scrollbar_mouse_up(cx);
                            }
                        });
                    }
                });
            },
        )
        .size_full();

        let bar = div().id(id).absolute().occlude().cursor(match axis {
            EditorScrollbarAxis::Vertical => CursorStyle::ResizeUpDown,
            EditorScrollbarAxis::Horizontal => CursorStyle::ResizeLeftRight,
        });
        let bar = match axis {
            EditorScrollbarAxis::Vertical => bar.top_0().right_0().h_full().w(vertical_lane_width),
            EditorScrollbarAxis::Horizontal => {
                bar.left_0().bottom_0().w_full().h(horizontal_hit_height)
            }
        };
        bar.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.editor_scrollbar_mouse_down(target, axis, event, window, cx);
            }),
        )
        .on_mouse_move(
            cx.listener(move |this, event: &gpui::MouseMoveEvent, _window, cx| {
                this.editor_scrollbar_mouse_move(target, axis, event, cx);
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _event: &gpui::MouseUpEvent, _window, cx| {
                this.editor_scrollbar_mouse_up(cx);
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _event: &gpui::MouseUpEvent, _window, cx| {
                this.editor_scrollbar_mouse_up(cx);
            }),
        )
        .on_hover(cx.listener(move |this, hovered, _window, cx| {
            if this.scrollbar_base_mut(axis).set_hovered(*hovered) {
                cx.notify();
            }
        }))
        .on_scroll(cx.listener(
            move |this, event: &gpui::ScrollEvent, _window, cx| match target {
                EditorScrollbarTarget::Editor => this.editor_mouse_wheel(event, cx),
                EditorScrollbarTarget::Diff => this.diff_mouse_wheel(event, cx),
            },
        ))
        .child(canvas)
        .into_any_element()
    }

    pub(super) fn editor_overview_marks(&self, file: &OpenFile) -> Vec<ScrollbarMark> {
        // The thumb is scaled by the virtual list's visible rows, so a change
        // on a line hidden inside a fold is drawn at that fold's row.
        let folds = self.editor_fold_model(file);
        let line_count = folds.rows.len();
        let buffer_lines = self.editor_line_index(file).len();
        self.quick_diff_marks
            .get(&file.path)
            .map_or_else(Vec::new, |changes| {
                // `QuickDiffMark::line` is one-based; keep the filter that
                // `quick_diff_scrollbar_marks` applies to stale marks.
                let mapped: Vec<QuickDiffMark> = changes
                    .iter()
                    .filter(|mark| mark.line > 0 && mark.line <= buffer_lines)
                    .map(|mark| QuickDiffMark {
                        line: folds.row_for_line(mark.line - 1) + 1,
                        kind: mark.kind,
                    })
                    .collect();
                quick_diff_scrollbar_marks(&mapped, line_count)
            })
    }

    pub(super) fn diff_overview_marks(
        &self,
        rows: &[DiffListRow],
        diff: &FileDiff,
    ) -> Vec<ScrollbarMark> {
        diff_scrollbar_marks(rows, diff)
    }
}

#[cfg(test)]
mod tests {
    use super::super::diff::diff_list_rows;
    use super::*;

    #[test]
    fn overview_scrollbar_pointer_maps_inside_the_track() {
        assert_eq!(
            scrollbar_offset_for_pointer(0.0, 0.0, 100.0, 20.0, 10.0, 200.0),
            0.0
        );
        assert_eq!(
            scrollbar_offset_for_pointer(100.0, 0.0, 100.0, 20.0, 10.0, 200.0),
            200.0
        );
        assert_eq!(
            scrollbar_offset_for_pointer(50.0, 0.0, 100.0, 20.0, 10.0, 200.0),
            100.0
        );
        assert_eq!(
            scrollbar_offset_for_pointer(-20.0, 0.0, 100.0, 20.0, 10.0, 200.0),
            0.0
        );
        assert_eq!(
            scrollbar_offset_for_pointer(120.0, 0.0, 100.0, 20.0, 10.0, 200.0),
            200.0
        );
        assert_eq!(
            scrollbar_offset_for_pointer(50.0, 0.0, 20.0, 20.0, 10.0, 200.0),
            0.0
        );
    }

    #[test]
    fn shifted_wheel_maps_to_horizontal_scrolling() {
        let event = gpui::ScrollEvent {
            delta: ScrollDelta::Pixels(Point {
                x: px(7.0),
                y: px(-11.0),
            }),
            modifiers: gpui::Modifiers {
                shift: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(wheel_scroll_delta(&event, px(20.0)), (-4.0, 0.0));
    }

    #[test]
    fn horizontal_scrollbar_uses_the_wide_virtual_list_content() {
        let handle = UniformListScrollHandle::new();
        {
            let mut state = handle.0.borrow_mut();
            state.last_item_size = Some(gpui::ItemSize {
                item: Size {
                    width: px(100.0),
                    height: px(80.0),
                },
                contents: Size {
                    width: px(400.0),
                    height: px(80.0),
                },
            });
            state.base_handle.set_offset(Point {
                x: px(-150.0),
                y: px(0.0),
            });
        }
        let bounds = Bounds::new(
            Point {
                x: px(0.0),
                y: px(0.0),
            },
            Size {
                width: px(100.0),
                height: px(80.0),
            },
        );
        let metrics =
            scrollbar_metrics(&handle, bounds, EditorScrollbarAxis::Horizontal, px(24.0)).unwrap();
        assert!(metrics.scrollable);
        assert_eq!(metrics.track_extent, 100.0);
        assert_eq!(metrics.max_offset, 300.0);
        assert_eq!(metrics.thumb_extent, 25.0);
        assert_eq!(metrics.thumb_origin, 37.5);
    }

    #[test]
    fn diff_horizontal_scrollbar_tracks_the_shared_text_offset() {
        let old = format!("{}\n", "a".repeat(200));
        let new = format!("{}\n", "b".repeat(220));
        let diff = FileDiff::build(
            "x",
            "x",
            false,
            Some(old.as_bytes()),
            Some(new.as_bytes()),
            false,
        );
        let file = OpenFile::from_file_diff(diff, None, None, PathBuf::new(), None);
        let view = file.diff.unwrap();
        view.borrow_mut().h_scroll = 500.0;
        let bounds = Bounds::new(
            Point {
                x: px(0.0),
                y: px(0.0),
            },
            Size {
                width: px(500.0),
                height: px(400.0),
            },
        );
        let metrics = diff_horizontal_metrics(&view, bounds, 8.0, 1.0, px(24.0)).unwrap();
        assert!(metrics.scrollable);
        assert!(metrics.max_offset > 1_000.0);
        assert!(metrics.thumb_origin > 0.0);
        assert!(metrics.thumb_origin + metrics.thumb_extent <= metrics.track_extent);
    }

    #[test]
    fn quick_diff_overview_marks_merge_adjacent_lines() {
        let changes = [
            QuickDiffMark {
                line: 2,
                kind: QuickDiffKind::Modified,
            },
            QuickDiffMark {
                line: 3,
                kind: QuickDiffKind::Modified,
            },
            QuickDiffMark {
                line: 4,
                kind: QuickDiffKind::Modified,
            },
            QuickDiffMark {
                line: 7,
                kind: QuickDiffKind::Added,
            },
        ];
        let marks = quick_diff_scrollbar_marks(&changes, 10);
        assert_eq!(marks.len(), 2);
        assert_eq!(marks[0].kind, ScrollbarMarkKind::Modified);
        assert_eq!(marks[0].start, 0.1);
        assert!((marks[0].end - 0.4).abs() < f32::EPSILON);
        assert_eq!(marks[1].kind, ScrollbarMarkKind::Added);
        assert!((marks[1].start - 0.6).abs() < f32::EPSILON);
        assert!((marks[1].end - 0.7).abs() < f32::EPSILON);
    }

    #[test]
    fn diff_overview_marks_follow_the_flattened_diff_rows() {
        let old = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";
        let new = "one\ntwo changed\nthree\nfour\nfive\nsix\nseven changed\neight\n";
        let diff = FileDiff::build(
            "x",
            "x",
            false,
            Some(old.as_bytes()),
            Some(new.as_bytes()),
            false,
        );
        let rows = diff_list_rows(&diff, &HashSet::new());
        let marks = diff_scrollbar_marks(&rows, &diff);
        assert!(!marks.is_empty());
        assert!(
            marks
                .iter()
                .all(|mark| { mark.start >= 0.0 && mark.end <= 1.0 && mark.start < mark.end })
        );
    }

    #[test]
    fn overview_marks_are_bounded_for_pathological_diffs() {
        let changes: Vec<_> = (1..=2_000)
            .map(|line| QuickDiffMark {
                line,
                kind: if line % 2 == 0 {
                    QuickDiffKind::Added
                } else {
                    QuickDiffKind::Deleted
                },
            })
            .collect();
        let marks = quick_diff_scrollbar_marks(&changes, 2_000);
        assert!(marks.len() <= MAX_SCROLLBAR_MARKS);
        assert_eq!(marks.first().map(|mark| mark.start), Some(0.0));
        assert!((marks.last().unwrap().end - 1.0).abs() < f32::EPSILON);
    }
}
