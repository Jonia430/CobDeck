//! Entity-owned boundaries for the three visible columns.
//!
//! `CobDeckApp` remains the window shell. Each column below is a long-lived
//! GPUI view that observes the shell for shared-state changes, while local
//! interaction (hover, scroll and row state) invalidates only the column that
//! owns it.

use super::*;

use crate::ui::status_mark::{self, StatusMarkView};
use gpui::{App, AppContext, FocusHandle, Subscription, WeakEntity};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// The per-row status mark entities, keyed by session pane id or tab id. The
/// column that owns a key creates and drops its entity outside `Render`; rows
/// only update the spec of the entity they find here.
type StatusMarks = Rc<RefCell<HashMap<String, Entity<StatusMarkView>>>>;

const COLUMN_RENDER_TRACE_ENV: &str = "COBDECK_COLUMN_RENDER_TRACE";

#[derive(Clone, Copy)]
enum ColumnRender {
    Shell,
    Workspace,
    Terminal,
    Dock,
    Files,
    Search,
    Git,
}

impl ColumnRender {
    const ALL: [Self; 7] = [
        Self::Shell,
        Self::Workspace,
        Self::Terminal,
        Self::Dock,
        Self::Files,
        Self::Search,
        Self::Git,
    ];

    fn index(self) -> usize {
        self as usize
    }

    fn label(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Workspace => "workspace",
            Self::Terminal => "terminal",
            Self::Dock => "dock",
            Self::Files => "files",
            Self::Search => "search",
            Self::Git => "git",
        }
    }
}

/// Developer-only counters for proving that a local interaction stays inside
/// its column. The environment gate is resolved once; a normal app run only
/// carries the disabled bool.
struct ColumnRenderCounts {
    enabled: bool,
    counts: [AtomicU64; ColumnRender::ALL.len()],
}

impl ColumnRenderCounts {
    fn new() -> Self {
        Self {
            enabled: std::env::var_os(COLUMN_RENDER_TRACE_ENV).is_some(),
            counts: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    fn record(&self, column: ColumnRender) {
        if !self.enabled {
            return;
        }
        self.counts[column.index()].fetch_add(1, Ordering::Relaxed);
        let counts = ColumnRender::ALL.map(|column| {
            format!(
                "{}={}",
                column.label(),
                self.counts[column.index()].load(Ordering::Relaxed)
            )
        });
        log::info!("column render: {}", counts.join(" "));
    }
}

/// The long-lived views composed by [`CobDeckApp::render`].
pub(super) struct ColumnViews {
    pub(super) workspace: Entity<WorkspaceView>,
    pub(super) terminal: Entity<TerminalWorkspaceView>,
    pub(super) dock: Entity<DockView>,
    pub(super) files: Entity<FilesView>,
    pub(super) search: Entity<SearchView>,
    pub(super) git: Entity<GitView>,
    pub(super) files_ui: FilesUiState,
    pub(super) session_marks: StatusMarks,
    pub(super) tab_marks: StatusMarks,
    counts: Arc<ColumnRenderCounts>,
}

impl ColumnViews {
    pub(super) fn new(cx: &mut Context<CobDeckApp>) -> Self {
        let app = cx.entity();
        let counts = Arc::new(ColumnRenderCounts::new());
        let session_marks: StatusMarks = Rc::new(RefCell::new(HashMap::new()));
        let tab_marks: StatusMarks = Rc::new(RefCell::new(HashMap::new()));
        let files = cx.new(|cx| FilesView::new(app.clone(), counts.clone(), cx));
        let files_ui = files.read(cx).ui_state();
        let search = cx.new(|cx| SearchView::new(app.clone(), counts.clone(), cx));
        let git = cx.new(|cx| GitView::new(app.clone(), counts.clone(), cx));
        let dock = cx.new(|cx| {
            DockView::new(
                app.clone(),
                files.clone(),
                search.clone(),
                git.clone(),
                counts.clone(),
                cx,
            )
        });
        let workspace =
            cx.new(|cx| WorkspaceView::new(app.clone(), counts.clone(), session_marks.clone(), cx));
        let terminal = cx.new(|cx| {
            TerminalWorkspaceView::new(app.clone(), counts.clone(), tab_marks.clone(), cx)
        });
        Self {
            workspace,
            terminal,
            dock,
            files,
            search,
            git,
            files_ui,
            session_marks,
            tab_marks,
            counts,
        }
    }

    pub(super) fn record_shell_render(&self) {
        self.counts.record(ColumnRender::Shell);
    }

    /// Create or drop the status-mark entities for the rows this window can
    /// show. Called after construction and on every shell change, never from a
    /// `Render` (a child created during its parent's render would make the
    /// parent rebuild on each pulse).
    pub(super) fn reconcile_marks(&self, app: &CobDeckApp, cx: &mut impl AppContext) {
        reconcile_marks(
            app.panes.keys().map(String::as_str),
            &self.session_marks,
            cx,
        );
        reconcile_marks(
            app.layout.tabs.iter().map(|tab| tab.id.as_str()),
            &self.tab_marks,
            cx,
        );
    }
}

fn reconcile_marks<'a>(
    keys: impl Iterator<Item = &'a str>,
    marks: &StatusMarks,
    cx: &mut impl AppContext,
) {
    let keys: HashSet<&str> = keys.collect();
    let mut marks = marks.borrow_mut();
    marks.retain(|key, _| keys.contains(key.as_str()));
    for key in keys {
        marks
            .entry(key.to_string())
            .or_insert_with(|| status_mark::placeholder(cx));
    }
}

/// A weak link back to the shell plus the observer that makes a shell change
/// invalidate this view. The link is weak so the child never keeps the window
/// root alive on its own.
struct ViewBoundary<T: 'static> {
    entity: WeakEntity<T>,
    _app_observation: Subscription,
}

impl<T: 'static> ViewBoundary<T> {
    fn new<C: 'static>(entity: Entity<T>, cx: &mut Context<C>) -> Self {
        let observation = cx.observe(&entity, |_, _, cx| cx.notify());
        Self {
            entity: entity.downgrade(),
            _app_observation: observation,
        }
    }

    fn update<R>(
        &self,
        cx: &mut App,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Option<R> {
        self.entity.update(cx, update).ok()
    }
}

type AppBoundary = ViewBoundary<CobDeckApp>;

pub(super) struct WorkspaceView {
    app: WeakEntity<CobDeckApp>,
    /// The observer that keeps this column in step with shell changes and the
    /// per-session status marks in step with the live panes.
    _app_observation: Subscription,
    counts: Arc<ColumnRenderCounts>,
}

impl WorkspaceView {
    fn new(
        app: Entity<CobDeckApp>,
        counts: Arc<ColumnRenderCounts>,
        marks: StatusMarks,
        cx: &mut Context<Self>,
    ) -> Self {
        let observation = cx.observe(&app, move |_, app, cx| {
            let keys: Vec<String> = app.read(cx).panes.keys().cloned().collect();
            reconcile_marks(keys.iter().map(String::as_str), &marks, cx);
            cx.notify();
        });
        Self {
            app: app.downgrade(),
            _app_observation: observation,
            counts,
        }
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.counts.record(ColumnRender::Workspace);
        self.app
            .update(cx, |app, cx| app.render_workspace_column(window, cx))
            .unwrap_or_else(|_| div().into_any_element())
    }
}

pub(super) struct TerminalWorkspaceView {
    app: WeakEntity<CobDeckApp>,
    _app_observation: Subscription,
    counts: Arc<ColumnRenderCounts>,
    pane_tabs_scroll: ScrollHandle,
    pane_tabs_active_seen: RefCell<Option<String>>,
}

impl TerminalWorkspaceView {
    fn new(
        app: Entity<CobDeckApp>,
        counts: Arc<ColumnRenderCounts>,
        marks: StatusMarks,
        cx: &mut Context<Self>,
    ) -> Self {
        let observation = cx.observe(&app, move |_, app, cx| {
            let keys: Vec<String> = app
                .read(cx)
                .layout
                .tabs
                .iter()
                .map(|tab| tab.id.clone())
                .collect();
            reconcile_marks(keys.iter().map(String::as_str), &marks, cx);
            cx.notify();
        });
        Self {
            app: app.downgrade(),
            _app_observation: observation,
            counts,
            pane_tabs_scroll: ScrollHandle::new(),
            pane_tabs_active_seen: RefCell::new(None),
        }
    }
}

impl Render for TerminalWorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.counts.record(ColumnRender::Terminal);
        let scroll = self.pane_tabs_scroll.clone();
        let active_seen = &self.pane_tabs_active_seen;
        self.app
            .update(cx, |app, cx| {
                app.render_terminal_workspace(scroll, active_seen, window, cx)
            })
            .unwrap_or_else(|_| div().into_any_element())
    }
}

pub(super) struct DockView {
    app: AppBoundary,
    files: Entity<FilesView>,
    search: Entity<SearchView>,
    git: Entity<GitView>,
    counts: Arc<ColumnRenderCounts>,
}

impl DockView {
    fn new(
        app: Entity<CobDeckApp>,
        files: Entity<FilesView>,
        search: Entity<SearchView>,
        git: Entity<GitView>,
        counts: Arc<ColumnRenderCounts>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            app: AppBoundary::new(app, cx),
            files,
            search,
            git,
            counts,
        }
    }
}

impl Render for DockView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.counts.record(ColumnRender::Dock);
        let files = self.files.clone();
        let search = self.search.clone();
        let git = self.git.clone();
        self.app
            .update(cx, |app, cx| {
                let body = if !app.show_dock {
                    div().into_any_element()
                } else if app.dock_tab == DockTab::Git {
                    git.into_any_element()
                } else if app.dock_tab == DockTab::Search {
                    search.into_any_element()
                } else {
                    files.into_any_element()
                };
                app.render_dock(body, window, cx)
            })
            .unwrap_or_else(|| div().into_any_element())
    }
}

pub(super) struct FilesView {
    app: AppBoundary,
    counts: Arc<ColumnRenderCounts>,
    ui: FilesUiState,
}

impl FilesView {
    fn new(
        app: Entity<CobDeckApp>,
        counts: Arc<ColumnRenderCounts>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            app: AppBoundary::new(app, cx),
            counts,
            ui: FilesUiState {
                tree_scroll: UniformListScrollHandle::new(),
                files_selection: Rc::new(RefCell::new(None)),
                files_focus: cx.focus_handle(),
                inline_file_edit: Rc::new(RefCell::new(None)),
                inline_file_generation: Rc::new(Cell::new(0)),
            },
        }
    }

    pub(super) fn ui_state(&self) -> FilesUiState {
        self.ui.clone()
    }

    pub(super) fn scroll_to_item(&mut self, index: usize, strategy: ScrollStrategy) {
        self.ui.tree_scroll.scroll_to_item(index, strategy);
    }
}

impl Render for FilesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.counts.record(ColumnRender::Files);
        let ui_state = self.ui_state();
        self.app
            .update(cx, |app, cx| {
                let width = app.dock_panel_width(logical_window_size(window).0);
                app.render_files(width, &ui_state, cx)
            })
            .unwrap_or_else(|| div().into_any_element())
    }
}

#[derive(Clone)]
pub(super) struct FilesUiState {
    pub(super) tree_scroll: UniformListScrollHandle,
    pub(super) files_selection: Rc<RefCell<Option<FilesSelection>>>,
    pub(super) files_focus: FocusHandle,
    pub(super) inline_file_edit: Rc<RefCell<Option<InlineFileEdit>>>,
    pub(super) inline_file_generation: Rc<Cell<u64>>,
}

pub(super) struct SearchView {
    app: AppBoundary,
    counts: Arc<ColumnRenderCounts>,
    scroll: UniformListScrollHandle,
}

impl SearchView {
    fn new(
        app: Entity<CobDeckApp>,
        counts: Arc<ColumnRenderCounts>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            app: AppBoundary::new(app, cx),
            counts,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub(super) fn scroll_to_item(&mut self, index: usize, strategy: ScrollStrategy) {
        self.scroll.scroll_to_item(index, strategy);
    }
}

impl Render for SearchView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.counts.record(ColumnRender::Search);
        let scroll = &self.scroll;
        self.app
            .update(cx, |app, cx| app.render_search(scroll, cx))
            .unwrap_or_else(|| div().into_any_element())
    }
}

pub(super) struct GitView {
    app: AppBoundary,
    counts: Arc<ColumnRenderCounts>,
    scroll: UniformListScrollHandle,
}

impl GitView {
    fn new(
        app: Entity<CobDeckApp>,
        counts: Arc<ColumnRenderCounts>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            app: AppBoundary::new(app, cx),
            counts,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub(super) fn scroll_to_item(&mut self, index: usize, strategy: ScrollStrategy) {
        self.scroll.scroll_to_item(index, strategy);
    }
}

impl Render for GitView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.counts.record(ColumnRender::Git);
        let scroll = &self.scroll;
        self.app
            .update(cx, |app, cx| app.render_git(scroll, cx))
            .unwrap_or_else(|| div().into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{Modifiers, Point, TestAppContext};

    #[derive(Default)]
    struct ProbeCounts {
        shell: Cell<usize>,
        files: Cell<usize>,
        workspace: Cell<usize>,
    }

    impl ProbeCounts {
        fn reset(&self) {
            self.shell.set(0);
            self.files.set(0);
            self.workspace.set(0);
        }

        fn snapshot(&self) -> (usize, usize, usize) {
            (self.shell.get(), self.files.get(), self.workspace.get())
        }
    }

    struct ProbeShell {
        files: Entity<HoverColumn>,
        workspace: Entity<HoverColumn>,
        counts: Rc<ProbeCounts>,
    }

    impl ProbeShell {
        fn new(cx: &mut Context<Self>) -> Self {
            let root = cx.entity();
            let counts = Rc::new(ProbeCounts::default());
            let files = cx.new(|cx| HoverColumn::new("files", root.clone(), counts.clone(), cx));
            let workspace =
                cx.new(|cx| HoverColumn::new("workspace", root.clone(), counts.clone(), cx));
            Self {
                files,
                workspace,
                counts,
            }
        }
    }

    impl Render for ProbeShell {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.counts
                .shell
                .set(self.counts.shell.get().saturating_add(1));
            div()
                .w(px(200.0))
                .h(px(52.0))
                .flex()
                .flex_row()
                .child(self.files.clone())
                .child(self.workspace.clone())
        }
    }

    struct HoverColumn {
        name: &'static str,
        _shell: ViewBoundary<ProbeShell>,
        counts: Rc<ProbeCounts>,
    }

    impl HoverColumn {
        fn new(
            name: &'static str,
            shell: Entity<ProbeShell>,
            counts: Rc<ProbeCounts>,
            cx: &mut Context<Self>,
        ) -> Self {
            Self {
                name,
                _shell: ViewBoundary::new(shell, cx),
                counts,
            }
        }

        fn count(&self) -> &Cell<usize> {
            match self.name {
                "files" => &self.counts.files,
                "workspace" => &self.counts.workspace,
                _ => unreachable!("the probe has two named columns"),
            }
        }
    }

    impl Render for HoverColumn {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.count().set(self.count().get().saturating_add(1));
            let theme = theme::snapshot();
            let mut rows = div().id(self.name).w(px(100.0)).h_full().flex().flex_col();
            for row in 0..2 {
                let row_id = SharedString::from(format!("{}-{row}", self.name));
                rows = rows.child(kit::row(
                    div().id(row_id).w_full(),
                    &theme,
                    kit::RowProps::list(),
                ));
            }
            rows
        }
    }

    #[gpui::test]
    fn hover_only_rerenders_the_owning_column(cx: &mut TestAppContext) {
        let (shell, cx) = cx.add_window_view(|_, cx| ProbeShell::new(cx));
        let counts = shell.read_with(cx, |shell, _| shell.counts.clone());

        let outside = Point::new(px(190.0), px(90.0));
        let files_first = Point::new(px(10.0), px(13.0));
        let files_second = Point::new(px(10.0), px(39.0));
        let workspace_first = Point::new(px(110.0), px(13.0));

        cx.simulate_mouse_move(outside, None, Modifiers::default());
        counts.reset();
        cx.simulate_mouse_move(files_first, None, Modifiers::default());
        assert!(
            counts.files.get() > 0,
            "the FILES row hover must repaint FilesView"
        );
        assert_eq!(
            (counts.shell.get(), counts.workspace.get()),
            (0, 0),
            "the FILES hover must not repaint the shell or WorkspaceView"
        );

        let after_first = counts.snapshot();
        cx.simulate_mouse_move(files_second, None, Modifiers::default());
        assert!(
            counts.files.get() > after_first.1,
            "crossing another FILES row must repaint FilesView"
        );
        assert_eq!(
            (counts.shell.get(), counts.workspace.get()),
            (after_first.0, after_first.2),
            "crossing FILES rows must not repaint other columns"
        );

        cx.simulate_mouse_move(outside, None, Modifiers::default());
        counts.reset();
        cx.simulate_mouse_move(workspace_first, None, Modifiers::default());
        assert!(
            counts.workspace.get() > 0,
            "the workspace row hover must repaint WorkspaceView"
        );
        assert_eq!(
            (counts.shell.get(), counts.files.get()),
            (0, 0),
            "the workspace hover must not repaint the shell or FilesView"
        );
    }
}
