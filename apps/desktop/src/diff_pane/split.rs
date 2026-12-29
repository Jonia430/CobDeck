//! A side-by-side Git diff built from two KIT editor buffers. The working
//! copy is the same EditorPane used by normal files, including save checks,
//! undo, IME, autosave, and close confirmation. Only display rows are padded.
use super::model::{Row, Source};
use super::*;
use crate::editor::{EditorEvent, EditorPane, code_editor_gutter_style, editor_language};
use cob_fs::FileContent;
use gpui_kit::component::input::{
    Editor, EditorState, FoldRange, LineDecoration, LineDecorationCollection,
    LineDecorationProvider, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle,
    RopeExt as _, Spacer, SpacerProvider,
};
use gpui_kit::{App, Hsla, Task, relative};
use std::{sync::Arc, time::Duration};

struct Changes {
    side: usize,
    lines: Vec<usize>,
}

fn tint(side: usize, cx: &App) -> Hsla {
    if side == 0 {
        cx.theme().danger
    } else {
        cx.theme().success
    }
}

impl LineDecorationProvider for Changes {
    fn line_decorations(&self, rows: Range<usize>, cx: &App) -> Vec<LineDecoration> {
        let color = tint(self.side, cx).opacity(0.12);
        let first = self.lines.partition_point(|n| *n < rows.start);
        self.lines[first..]
            .iter()
            .take_while(|n| **n < rows.end)
            .map(|n| LineDecoration::new(*n).with_background(color))
            .collect()
    }
}

#[derive(Default)]
struct Padding(Vec<Spacer>);

impl SpacerProvider for Padding {
    fn spacers(&self, lines: Range<usize>, cx: &App) -> Vec<Spacer> {
        let background = cx.theme().muted_foreground.opacity(0.065);
        self.0
            .iter()
            .filter(|s| lines.contains(&s.line()))
            .cloned()
            .map(|s| s.with_background(background))
            .collect()
    }
}

/// Align the following pair after a pure insertion, a deletion or a long
/// wrapped line. Attaching leading gaps to the *next* line also works when the
/// preceding line is hidden inside a fold.
fn padding(rows: &[Row], mut height: impl FnMut(usize, usize) -> usize) -> [Vec<Spacer>; 2] {
    let mut result = [Vec::new(), Vec::new()];
    let mut gap = [0; 2];
    let mut last = [None; 2];
    for row in rows {
        let sizes = [0, 1].map(|i| row.sides[i].map_or(0, |n| height(i, n)));
        for i in 0..2 {
            if let Some(n) = row.sides[i]
                && sizes[i] != 0
            {
                if gap[i] > 0 {
                    result[i].push(Spacer::above(n, gap[i]));
                    gap[i] = 0;
                }
                last[i] = Some(n);
            }
            gap[i] += sizes[1 - i].saturating_sub(sizes[i]);
        }
    }
    for i in 0..2 {
        if gap[i] == 0 {
            continue;
        }
        if let Some(n) = last[i] {
            result[i].push(Spacer::below(n, gap[i]));
        } else if gap[i] > 1 {
            // An empty editor already has a single empty line.
            result[i].push(Spacer::below(0, gap[i] - 1));
        }
    }
    result
}

struct Side {
    state: Entity<EditorState>,
    lines: LineDecorationCollection,
    spans: RangeDecorationCollection,
    matches: RangeDecorationCollection,
    folds: Vec<FoldRange>,
    padding: Rc<Padding>,
    offset: Point<Pixels>,
    version: usize,
}

impl Side {
    fn new(state: Entity<EditorState>, side: usize, cx: &mut App) -> Self {
        let (lines, spans, matches) = state.update(cx, |s, cx| {
            (
                s.create_line_decorations_collection(
                    Rc::new(Changes {
                        side,
                        lines: Vec::new(),
                    }),
                    cx,
                ),
                s.create_range_decorations_collection(Vec::new(), cx),
                s.create_range_decorations_collection(Vec::new(), cx),
            )
        });
        Self {
            state,
            lines,
            spans,
            matches,
            folds: Vec::new(),
            padding: Rc::default(),
            offset: Point::default(),
            version: usize::MAX,
        }
    }

    fn decorate(
        &mut self,
        side: usize,
        source: &Source,
        spans: Vec<Range<usize>>,
        folded: &[bool],
        cx: &mut App,
    ) {
        let color = tint(side, cx).opacity(0.23);
        self.lines.set_provider(
            Rc::new(Changes {
                side,
                lines: source.changed_lines(side),
            }),
            cx,
        );
        self.spans.set(
            spans
                .into_iter()
                .map(|r| {
                    RangeDecoration::new(r)
                        .with_style(RangeDecorationStyle::Fill)
                        .with_color(color)
                })
                .collect(),
            cx,
        );
        self.folds = source.folds.iter().map(|pair| pair[side]).collect();
        let labels: Vec<_> = self
            .folds
            .iter()
            .map(|f| {
                (
                    f.start_line,
                    tr_args(
                        "展开 {count} 行",
                        &[("count", (f.end_line - f.start_line - 1).to_string())],
                    ),
                )
            })
            .collect();
        self.state.update(cx, |s, cx| {
            s.set_fold_background(Some(cx.theme().primary.opacity(0.06)), cx);
            let bg = cx.theme().primary.opacity(0.11);
            let fg = cx.theme().foreground;
            s.set_fold_placeholder_renderer(
                Some(Rc::new(move |start| {
                    let title = labels
                        .binary_search_by_key(&start, |(line, _)| *line)
                        .ok()
                        .map(|ix| labels[ix].1.clone())
                        .unwrap_or_else(|| "…".to_owned());
                    div()
                        .id((
                            if side == 0 {
                                "diff-fold-left"
                            } else {
                                "diff-fold-right"
                            },
                            start,
                        ))
                        .ml_2()
                        .px_2()
                        .rounded_sm()
                        .bg(bg)
                        .text_color(fg)
                        .text_xs()
                        .cursor_pointer()
                        .child(title)
                        .into_any_element()
                })),
                cx,
            );
        });
        self.install_folds(folded, cx);
    }

    fn install_folds(&self, folded: &[bool], cx: &mut App) {
        self.state.update(cx, |s, cx| {
            s.apply_highlighter_fold_candidates(self.folds.clone(), cx);
            s.unfold_all(cx);
            s.set_initial_folded_lines(
                self.folds
                    .iter()
                    .zip(folded)
                    .filter_map(|(range, active)| active.then_some(range.start_line)),
                cx,
            );
        });
    }
}

pub(super) struct SplitView {
    pub(super) source: Arc<Source>,
    // The displayed hunks can differ from the host's hunk numbers while
    // typing. Undo back to clean must restore those numbers immediately.
    saved: Arc<Source>,
    pub(super) editor: Option<Entity<EditorPane>>,
    sides: [Side; 2],
    folded: Vec<bool>,
    current: Option<usize>,
    wrap: bool,
    rail_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    last_rail_bounds: Option<Bounds<Pixels>>,
    editing: bool,
    update: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

fn readonly_editor(
    text: &str,
    path: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<EditorState> {
    cx.new(|cx| {
        let mut s = EditorState::new(window, cx)
            .default_value(text.to_owned())
            .language(editor_language(path, "text"))
            .soft_wrap(false)
            .folding(true);
        s.set_readonly(true, cx);
        s
    })
}

impl SplitView {
    pub(super) fn new(
        pane: &DiffPane,
        source: Arc<Source>,
        content: Option<FileContent>,
        window: &mut Window,
        cx: &mut Context<DiffPane>,
    ) -> Self {
        let left = readonly_editor(
            &source.text[0],
            pane.orig_path.as_deref().unwrap_or(&pane.path),
            window,
            cx,
        );
        let editor = content
            .map(|file| cx.new(|cx| EditorPane::new_diff(window, cx, &file, pane.backend.clone())));
        let right = if let Some(e) = &editor {
            let state = e.read(cx).diff_state();
            state.update(cx, |s, cx| s.set_folding(true, window, cx));
            state
        } else {
            readonly_editor(&source.text[1], &pane.path, window, cx)
        };
        let mut subscriptions = Vec::new();
        for (side, state) in [&left, &right].into_iter().enumerate() {
            subscriptions.push(cx.observe(state, move |pane, _, cx| {
                if let Some(split) = &mut pane.review.split {
                    split.observe(side, cx);
                }
            }));
        }
        if let Some(editor) = &editor {
            subscriptions.push(cx.subscribe(editor, |pane, e, event: &EditorEvent, cx| {
                match event {
                    EditorEvent::Saved | EditorEvent::Reloaded => pane.reload_after_write(cx),
                    EditorEvent::Changed if e.read(cx).is_dirty() => cx.emit(DiffPaneEvent::Pin),
                    EditorEvent::Changed if pane.review.reload_when_clean => pane.load(cx),
                    _ => {}
                }
                cx.notify();
            }));
            subscriptions.push(cx.subscribe(&right, |pane, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(split) = &mut pane.review.split
                {
                    split.queue_update(cx);
                    if !split.editing && pane.find_open {
                        pane.refresh_find_results(false, cx);
                    }
                }
            }));
        }
        let mut view = Self {
            saved: source.clone(),
            source,
            editor,
            sides: [Side::new(left, 0, cx), Side::new(right, 1, cx)],
            folded: Vec::new(),
            current: None,
            wrap: false,
            editing: false,
            rail_bounds: Rc::default(),
            last_rail_bounds: None,
            update: None,
            _subscriptions: subscriptions,
        };
        view.folded = vec![!pane.review.expanded; view.source.folds.len()];
        view.decorate(cx);
        view
    }

    pub(super) fn matches(
        &self,
        source: &Arc<Source>,
        content: Option<&FileContent>,
        cx: &App,
    ) -> bool {
        !self.editing
            && self.editor.as_ref().and_then(|e| e.read(cx).diff_etag())
                == content.map(|file| file.etag.as_str())
            && self.editor.is_some() == content.is_some()
            && self.source == *source
    }

    pub(super) fn reload(
        &mut self,
        source: Arc<Source>,
        content: Option<FileContent>,
        expanded: bool,
        window: &mut Window,
        cx: &mut Context<DiffPane>,
    ) {
        self.update = None;
        self.editing = false;
        self.saved = source.clone();
        for i in 0..2 {
            if i == 1 && self.editor.is_some() {
                continue;
            }
            if self.source.text[i] != source.text[i] {
                self.sides[i]
                    .state
                    .update(cx, |s, cx| s.set_value(source.text[i].clone(), window, cx));
            }
        }
        if let (Some(e), Some(file)) = (&self.editor, content) {
            e.update(cx, |e, cx| e.sync_diff_file(file, window, cx));
        }
        self.replace(source, expanded, cx);
    }

    fn replace(&mut self, source: Arc<Source>, expanded: bool, cx: &mut Context<DiffPane>) {
        // Preserve the user's open gaps on the stable base side. Never hide
        // newly entered text or move the caret inside a freshly created fold.
        let mut old = 0;
        self.folded = source
            .folds
            .iter()
            .map(|pair| {
                while old < self.source.folds.len()
                    && self.source.folds[old][0].end_line < pair[0].start_line
                {
                    old += 1;
                }
                if let Some(previous) = self.source.folds.get(old)
                    && previous[0].start_line <= pair[0].end_line
                {
                    self.folded[old]
                } else {
                    !expanded
                }
            })
            .collect();
        self.current = None;
        self.source = source;
        self.decorate(cx);
    }

    fn decorate(&mut self, cx: &mut Context<DiffPane>) {
        for (i, spans) in self.source.spans().into_iter().enumerate() {
            self.sides[i].decorate(i, &self.source, spans, &self.folded, cx);
        }
        self.align(cx);
        cx.notify();
    }

    fn queue_update(&mut self, cx: &mut Context<DiffPane>) {
        let dirty = self.editor.as_ref().is_some_and(|e| e.read(cx).is_dirty());
        if !dirty {
            if self.editing {
                self.update = None;
                self.editing = false;
                if !Arc::ptr_eq(&self.source, &self.saved) {
                    self.replace(self.saved.clone(), true, cx);
                }
                cx.notify();
            }
            return;
        }
        self.editing = true;
        let editor = self.sides[1].state.clone();
        let source = self.source.clone();
        // Replacing the task cancels obsolete calculations and their results.
        self.update = Some(cx.spawn(async move |pane, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(110))
                .await;
            let text = editor.read_with(cx, |s, _| s.text().to_string());
            let source = cx
                .background_executor()
                .spawn(async move { source.edited(text) })
                .await;
            let Some(source) = source else {
                return;
            };
            let _ = pane.update(cx, |pane, cx| {
                if let Some(split) = &mut pane.review.split
                    && split.sides[1].state == editor
                {
                    split.replace(Arc::new(source), true, cx);
                    if pane.find_open {
                        pane.refresh_find_results(false, cx);
                    }
                }
            });
        }));
        cx.notify();
    }

    fn align(&mut self, cx: &mut App) {
        let gaps = padding(&self.source.rows, |side, n| {
            if !self.wrap {
                return 1;
            }
            self.sides[side]
                .state
                .read(cx)
                .display_map()
                .visible_wrap_row_count_for_buffer_line(n)
        });
        for (side, pads) in self.sides.iter_mut().zip(gaps) {
            if side.padding.0 != pads {
                side.padding = Rc::new(Padding(pads));
                side.state.update(cx, |s, cx| {
                    s.set_spacer_provider(Some(side.padding.clone()), cx)
                });
            }
        }
    }

    pub(super) fn prepare(&mut self, wrap: bool, window: &mut Window, cx: &mut Context<DiffPane>) {
        if self.wrap != wrap {
            self.wrap = wrap;
            for side in &self.sides {
                side.state
                    .update(cx, |s, cx| s.set_soft_wrap(wrap, window, cx));
            }
            self.align(cx);
        }
    }

    // KIT installs syntax fold candidates during the first editor render,
    // sometimes without a notification. Check both maps after both editors
    // have been laid out, including when the surface was previously hidden.
    fn after_layout(&mut self, cx: &mut Context<DiffPane>) {
        let mut changed = self.last_rail_bounds != self.rail_bounds.get();
        self.last_rail_bounds = self.rail_bounds.get();
        for i in 0..2 {
            let version = self.sides[i].state.read(cx).display_map().version();
            if self.sides[i].version != version {
                self.sides[i].version = version;
                changed = true;
            }
            self.observe(i, cx);
        }
        if changed {
            if self.wrap {
                self.align(cx);
            }
            cx.notify();
        }
    }

    fn observe(&mut self, i: usize, cx: &mut Context<DiffPane>) {
        let side = &self.sides[i];
        let state = side.state.read(cx);
        let offset = state.scroll_offset();
        let other = &self.sides[1 - i];
        let waiting = self.editing
            && self.update.is_some()
            && i == 1
            && state.text().len() != self.source.text[1].len();
        if !waiting && state.fold_candidates() != side.folds {
            // Syntax highlighters also publish folding candidates. In a diff
            // only paired context ranges may change the visible row count.
            side.install_folds(&self.folded, cx);
        } else if !waiting {
            for (n, range) in side.folds.iter().enumerate() {
                let folded = side
                    .state
                    .read(cx)
                    .display_map()
                    .is_folded_at(range.start_line);
                if self.folded[n] != folded {
                    self.folded[n] = folded;
                    let peer = other.folds[n].start_line;
                    other.state.update(cx, |s, cx| {
                        s.set_folded(peer, folded, cx);
                    });
                    cx.notify();
                }
            }
        }
        if offset != self.sides[i].offset {
            let old = self.sides[i].offset;
            self.sides[i].offset = offset;
            let peer = &self.sides[1 - i];
            if old.y != offset.y
                && (peer.state.read(cx).scroll_y_f64() - f64::from(f32::from(offset.y))).abs()
                    >= 0.5
            {
                // KIT applies scroll requests on its *next* layout. Only
                // record observed positions, or the peer's notification can
                // bounce the old offset back before that layout ever runs.
                peer.state.update(cx, |s, cx| {
                    s.set_scroll_y_f64(f64::from(f32::from(offset.y)), cx)
                });
            }
            cx.notify();
        }
    }

    pub(super) fn expand_all(&mut self, expanded: bool, cx: &mut App) {
        self.folded.fill(!expanded);
        for side in &self.sides {
            side.state.update(cx, |s, cx| {
                if expanded {
                    s.unfold_all(cx);
                } else {
                    s.fold_all(cx);
                }
            });
        }
    }

    pub(super) fn all_expanded(&self) -> bool {
        !self.folded.is_empty() && !self.folded.contains(&true)
    }

    fn expand_gap(&mut self, index: usize, cx: &mut App) {
        let Some(pair) = self.source.folds.get(index) else {
            return;
        };
        self.folded[index] = false;
        for (side, range) in self.sides.iter().zip(pair) {
            side.state.update(cx, |s, cx| {
                s.set_folded(range.start_line, false, cx);
            });
        }
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        let side = usize::from(self.source.exists[1]);
        self.sides[side]
            .state
            .update(cx, |s, cx| s.focus(window, cx));
    }

    pub(super) fn move_change(&mut self, forward: bool, cx: &mut Context<DiffPane>) {
        let count = self.source.hunks.len();
        if count == 0 {
            return;
        }
        let index = match self.current {
            Some(ix) if forward => (ix + 1) % count,
            Some(ix) => (ix + count - 1) % count,
            None if forward => 0,
            None => count - 1,
        };
        self.current = Some(index);
        let row = &self.source.rows[self.source.hunks[index]];
        if let Some(n) = row.sides[1] {
            self.reveal(1, n, &(0..0), cx);
        } else if let Some(n) = row.sides[0] {
            self.reveal(0, n, &(0..0), cx);
        }
    }

    pub(super) fn reveal_match(
        &mut self,
        position: &DiffLinePosition,
        span: &Range<usize>,
        cx: &mut Context<DiffPane>,
    ) {
        let side = usize::from(position.side() == DiffSide::Modified);
        self.reveal(side, position.line().saturating_sub(1), span, cx);
    }

    fn reveal(
        &mut self,
        side: usize,
        line: usize,
        span: &Range<usize>,
        cx: &mut Context<DiffPane>,
    ) {
        if let Some(index) = self
            .source
            .folds
            .iter()
            .position(|pair| pair[side].start_line < line && line < pair[side].end_line)
        {
            self.expand_gap(index, cx);
        }
        self.sides[side].state.update(cx, |s, cx| {
            let start = s.text().line_start_offset(line);
            s.set_selected_range(start + span.start..start + span.end, cx);
            if let Some(height) = s.line_height() {
                let row = s.display_map().buffer_line_to_display_row(line);
                let top = (height * row as f32 - s.input_bounds().size.height * 0.32).max(px(0.));
                s.set_scroll_y_f64(-f64::from(f32::from(top)), cx);
            }
        });
        cx.notify();
    }

    /// The live buffer can have different lines from the last saved patch.
    /// A shared context line is one result with two painted ranges.
    pub(super) fn find_matches(&self, path: &SharedString, query: &str) -> Vec<DiffMatch> {
        let mut lines = self.source.text.each_ref().map(|text| text.lines());
        let mut matches = Vec::new();
        for row in &self.source.rows {
            for (i, side) in [DiffSide::Original, DiffSide::Modified]
                .into_iter()
                .enumerate()
            {
                let Some(n) = row.sides[i] else {
                    continue;
                };
                let text = lines[i].next().unwrap_or_default();
                if !row.changed && i == 0 {
                    continue;
                }
                matches.extend(find_spans(text, query).into_iter().map(|span| DiffMatch {
                    position: DiffLinePosition::new(path.clone(), side, n + 1),
                    counterpart: row.sides[0].filter(|_| !row.changed).map(|old| {
                        DiffLinePosition::new(path.clone(), DiffSide::Original, old + 1)
                    }),
                    span,
                }));
            }
        }
        matches
    }

    pub(super) fn highlight(&self, results: &[DiffMatch], active: usize, cx: &mut App) {
        for (i, side) in self.sides.iter().enumerate() {
            let mut ranges = Vec::new();
            let text = side.state.read(cx).text();
            for (index, hit) in results.iter().enumerate() {
                for pos in std::iter::once(&hit.position).chain(hit.counterpart.as_ref()) {
                    if usize::from(pos.side() == DiffSide::Modified) != i {
                        continue;
                    }
                    let at = text.line_start_offset(pos.line().saturating_sub(1));
                    ranges.push(
                        RangeDecoration::new(at + hit.span.start..at + hit.span.end)
                            .with_color(cx.theme().warning.opacity(if index == active {
                                0.52
                            } else {
                                0.27
                            }))
                            .with_style(RangeDecorationStyle::Fill),
                    );
                }
            }
            side.matches.set(ranges, cx);
        }
    }

    fn column(&self, i: usize, label: String, path: String, cx: &App) -> AnyElement {
        let side = &self.sides[i];
        let count = self.source.counts[i];
        let title = if i == 0 {
            format!("−{count}")
        } else {
            format!("+{count}")
        };
        let label = crate::ui::copy_path::copy_path_control(
            ("diff-split-path", i),
            path,
            None,
            Label::new(label)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis(),
            cx,
        )
        .flex_1()
        .min_w_0();
        let content = if i == 1
            && let Some(editor) = &self.editor
        {
            editor.clone().into_any_element()
        } else {
            Editor::new(&side.state)
                .gutter_style(code_editor_gutter_style(cx))
                .readonly(true)
                .bordered(false)
                .appearance(false)
                .h(relative(1.))
                .into_any_element()
        };
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(26.))
                    .flex_shrink_0()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .bg(cx.theme().sidebar)
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(label)
                    .child(div().text_color(tint(i, cx)).child(title)),
            )
            .child(div().flex_1().min_h_0().w_full().child(content))
            .into_any_element()
    }

    fn controls(&self, pane: &DiffPane, cx: &mut Context<DiffPane>) -> AnyElement {
        use gpui_kit::assets::IconName;
        let measured = self.rail_bounds.clone();
        let owner = cx.weak_entity();
        let mut rail = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, _| measured.set(Some(bounds)),
                    move |_, _, _, cx| {
                        cx.defer(move |cx| {
                            let _ = owner.update(cx, |pane, cx| {
                                if pane.mode == DiffMode::Split
                                    && let Some(split) = &mut pane.review.split
                                {
                                    split.after_layout(cx);
                                }
                            });
                        });
                    },
                )
                .absolute()
                .inset_0(),
            );
        let Some(viewport) = self.rail_bounds.get() else {
            return rail.into_any_element();
        };
        let reference = self.sides[0].state.read(cx);
        let height = reference.line_height().unwrap_or(px(0.));
        for (index, pair) in self.source.folds.iter().enumerate() {
            if !self.folded[index] {
                continue;
            }
            let range = &pair[0];
            let Some(bounds) = reference.row_bounds(range.start_line) else {
                continue;
            };
            let top = bounds.top() - viewport.top();
            let title = tr_args(
                "展开 {count} 行未更改的内容",
                &[("count", (range.end_line - range.start_line - 1).to_string())],
            );
            rail = rail.child(
                div()
                    .absolute()
                    .top(top)
                    .left_0()
                    .w_full()
                    .h(height)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Button::new(("diff-expand", index))
                            .ghost()
                            .xsmall()
                            .compact()
                            .icon(IconName::ChevronsUpDown)
                            .tooltip(title)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(split) = &mut this.review.split {
                                    split.expand_gap(index, cx);
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }
        if pane.review.revision.is_none() || self.editing {
            return rail.into_any_element();
        }
        for (index, &row) in self.source.hunks.iter().enumerate() {
            let pair = &self.source.rows[row].sides;
            let i = usize::from(pair[1].is_some());
            let Some(n) = pair[i] else {
                continue;
            };
            let state = self.sides[i].state.read(cx);
            let Some(height) = state.line_height() else {
                continue;
            };
            // Use the editor's painted bounds, including wrapped rows,
            // spacer rows, and the vertical padding of the text viewport.
            let Some(rect) = state.row_bounds(n) else {
                continue;
            };
            let top = rect.top() - viewport.top();
            if top + height <= px(0.) || top >= viewport.size.height {
                continue;
            }
            rail = rail.child(
                div()
                    .absolute()
                    .top(top)
                    .left_0()
                    .w_full()
                    .h(height)
                    .flex()
                    .items_center()
                    .child(pane.hunk_controls(index, cx)),
            );
        }
        rail.into_any_element()
    }
}

impl DiffPane {
    #[cfg(test)]
    pub(crate) fn split_states(&self) -> Option<[Entity<EditorState>; 2]> {
        self.review
            .split
            .as_ref()
            .map(|view| [view.sides[0].state.clone(), view.sides[1].state.clone()])
    }

    pub(super) fn render_split(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(split) = self.review.split.as_ref() else {
            return div().into_any_element();
        };
        let titles = if self.staged {
            ["HEAD".to_string(), tr("暂存区")]
        } else {
            [tr("暂存区"), tr("工作区")]
        };
        let names = [
            self.orig_path.as_deref().unwrap_or(&self.path),
            self.path.as_str(),
        ];
        let [left, right] = [0, 1].map(|i| {
            let suffix =
                if i == 1 && !self.staged && split.editor.is_none() && split.source.exists[i] {
                    format!(" · {}", tr("只读"))
                } else {
                    String::new()
                };
            split.column(
                i,
                format!("{}  ·  {}{suffix}", titles[i], file_display_name(names[i])),
                names[i].to_string(),
                cx,
            )
        });
        let rail = split.controls(self, cx);
        h_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(left)
            .child(
                v_flex()
                    .w(px(if self.staged { 26. } else { 46. }))
                    .h_full()
                    .flex_shrink_0()
                    .bg(cx.theme().sidebar)
                    .border_x_1()
                    .border_color(cx.theme().border)
                    .child(div().h(px(26.)).flex_shrink_0())
                    .child(rail),
            )
            .child(right)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_aligns_wrapped_lines_and_missing_rows_without_touching_text() {
        let rows = [
            Row {
                sides: [None, Some(0)],
                changed: true,
            },
            Row {
                sides: [Some(0), Some(1)],
                changed: true,
            },
            Row {
                sides: [Some(1), Some(2)],
                changed: false,
            },
            Row {
                sides: [Some(2), None],
                changed: true,
            },
        ];
        let [left, right] = padding(&rows, |i, line| if i == 0 && line == 0 { 3 } else { 1 });
        assert_eq!(left, vec![Spacer::above(0, 1)]);
        assert_eq!(right, vec![Spacer::above(2, 2), Spacer::below(2, 1)]);
    }
}
