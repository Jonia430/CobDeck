//! Entity-owned boundaries for the three visible columns.
//!
//! `CobDeckApp` remains the window shell. Each column below is a long-lived
//! GPUI view that observes the shell for shared-state changes, while local
//! interaction (hover, scroll and row state) invalidates only the column that
//! owns it.

use super::*;

use gpui::{App, Subscription, WeakEntity};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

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
    counts: Arc<ColumnRenderCounts>,
}

impl ColumnViews {
    pub(super) fn new(cx: &mut Context<CobDeckApp>) -> Self {
        let app = cx.entity();
        let counts = Arc::new(ColumnRenderCounts::new());
        let files = cx.new(|cx| FilesView::new(app.clone(), counts.clone(), cx));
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
        let workspace = cx.new(|cx| WorkspaceView::new(app.clone(), counts.clone(), cx));
        let terminal = cx.new(|cx| TerminalWorkspaceView::new(app.clone(), counts.clone(), cx));
        Self {
            workspace,
            terminal,
            dock,
            counts,
        }
    }

    pub(super) fn record_shell_render(&self) {
        self.counts.record(ColumnRender::Shell);
    }
}

/// A weak link back to the shell plus the observer that makes a shell change
/// invalidate this view. The link is weak so the child never keeps the window
/// root alive on its own.
struct AppBoundary {
    app: WeakEntity<CobDeckApp>,
    _app_observation: Subscription,
}

impl AppBoundary {
    fn new<T: 'static>(app: Entity<CobDeckApp>, cx: &mut Context<T>) -> Self {
        let observation = cx.observe(&app, |_, _, cx| cx.notify());
        Self {
            app: app.downgrade(),
            _app_observation: observation,
        }
    }

    fn update<R>(
        &self,
        cx: &mut App,
        update: impl FnOnce(&mut CobDeckApp, &mut Context<CobDeckApp>) -> R,
    ) -> Option<R> {
        self.app.update(cx, update).ok()
    }
}

pub(super) struct WorkspaceView {
    app: AppBoundary,
    counts: Arc<ColumnRenderCounts>,
}

impl WorkspaceView {
    fn new(
        app: Entity<CobDeckApp>,
        counts: Arc<ColumnRenderCounts>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            app: AppBoundary::new(app, cx),
            counts,
        }
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.counts.record(ColumnRender::Workspace);
        self.app
            .update(cx, |app, cx| app.render_workspace_column(window, cx))
            .unwrap_or_else(|| div().into_any_element())
    }
}

pub(super) struct TerminalWorkspaceView {
    app: AppBoundary,
    counts: Arc<ColumnRenderCounts>,
}

impl TerminalWorkspaceView {
    fn new(
        app: Entity<CobDeckApp>,
        counts: Arc<ColumnRenderCounts>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            app: AppBoundary::new(app, cx),
            counts,
        }
    }
}

impl Render for TerminalWorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.counts.record(ColumnRender::Terminal);
        self.app
            .update(cx, |app, cx| app.render_terminal_workspace(window, cx))
            .unwrap_or_else(|| div().into_any_element())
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
        }
    }
}

impl Render for FilesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.counts.record(ColumnRender::Files);
        self.app
            .update(cx, |app, cx| {
                let width = app.dock_panel_width(logical_window_size(window).0);
                app.render_files(width, cx)
            })
            .unwrap_or_else(|| div().into_any_element())
    }
}

pub(super) struct SearchView {
    app: AppBoundary,
    counts: Arc<ColumnRenderCounts>,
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
        }
    }
}

impl Render for SearchView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.counts.record(ColumnRender::Search);
        self.app
            .update(cx, |app, cx| app.render_search(cx))
            .unwrap_or_else(|| div().into_any_element())
    }
}

pub(super) struct GitView {
    app: AppBoundary,
    counts: Arc<ColumnRenderCounts>,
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
        }
    }
}

impl Render for GitView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.counts.record(ColumnRender::Git);
        self.app
            .update(cx, |app, cx| app.render_git(cx))
            .unwrap_or_else(|| div().into_any_element())
    }
}
