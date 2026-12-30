//! Per-workspace search input and results, generation checks and cancellation.

use super::{DeckApp, Space, ToolKind};
use crate::i18n::{tr, tr_args};
use crate::search_model::{
    ContentFileRow, SearchMode, SearchQueryOptions, SearchToggle, hit_count,
};
use crate::server_events::WatchBatch;
use crate::tool_panel::SearchToolData;
use cob_fs::{Cancellation, FindHit};
use cob_search::SearchOptions;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The last SEARCH result for one workspace. Grouping happens when a result
/// lands, so the panel never regroups hits while painting.
#[derive(Clone, Default)]
pub(super) struct SearchState {
    /// The mode the stored result belongs to; `None` before the first run.
    mode: Option<SearchMode>,
    /// The query the stored result (or pending edit) belongs to.
    pub(super) query: String,
    pub(super) names: Arc<Vec<FindHit>>,
    pub(super) content: Arc<Vec<ContentFileRow>>,
    elapsed: Option<Duration>,
    truncated: bool,
    timed_out: bool,
    pub(super) error: Option<SharedString>,
    pub(super) searching: bool,
    /// Coalesce further watch events while a search is in flight.
    pub(super) refresh_pending: bool,
    /// Whether the stored result answered the current query.
    pub(super) searched: bool,
    cancelled: bool,
}

impl SearchState {
    pub(super) fn begin(&mut self, mode: SearchMode, query: String) {
        *self = Self {
            mode: Some(mode),
            query,
            searching: true,
            ..Self::default()
        };
    }

    /// The user stopped a running search.
    fn cancel(&mut self) {
        self.searching = false;
        self.searched = false;
        self.cancelled = true;
    }

    fn finish_names(&mut self, hits: Vec<FindHit>, truncated: bool, timed_out: bool) {
        self.names = Arc::new(hits);
        self.content = Arc::default();
        self.truncated = truncated;
        self.timed_out = timed_out;
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn status(&self, mode: SearchMode) -> SharedString {
        if self.query.is_empty() {
            return tr("输入查询开始搜索").into();
        }
        if self.searching {
            return tr("搜索中…").into();
        }
        if self.cancelled {
            return tr("已取消").into();
        }
        if self.mode != Some(mode) {
            return tr("切换模式后重新搜索").into();
        }
        if !self.searched {
            return tr("按 Enter 搜索").into();
        }
        if self.names.is_empty() && self.content.is_empty() && !self.timed_out && !self.truncated {
            return tr("没有找到匹配项").into();
        }
        match mode {
            SearchMode::Names => {
                let mut text =
                    tr_args("{count} 个文件", &[("count", self.names.len().to_string())]);
                if self.truncated {
                    text.push_str(&tr("（已截断）"));
                }
                if self.timed_out {
                    text.push_str(&tr("（超时）"));
                }
                text.into()
            }
            SearchMode::Content => {
                let mut text = tr_args(
                    "{files} 个文件 · {matches} 个匹配",
                    &[
                        ("files", self.content.len().to_string()),
                        ("matches", hit_count(&self.content).to_string()),
                    ],
                );
                if self.truncated {
                    text.push_str(&tr("（已截断）"));
                }
                if self.timed_out {
                    text.push_str(&tr("（超时）"));
                }
                text.into()
            }
        }
    }
}

/// What one search run produced before it is applied to a workspace.
pub(super) enum SearchOutcome {
    /// File-name hits, truncated, timed out.
    Names(Vec<FindHit>, bool, bool),
    /// Grouped rows, truncated, timed out.
    Content(Vec<ContentFileRow>, bool, bool),
    Failed(String),
}

/// Cap the response size independently of the workspace traversal budget.
const CONTENT_SEARCH_LIMIT: usize = 500;
const NAME_SEARCH_LIMIT: usize = 200;
const SEARCH_MAX_FILES: usize = 250_000;
const REMOTE_NAME_SEARCH_TIMEOUT: Duration = Duration::from_secs(15);
const REMOTE_CONTENT_SEARCH_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SearchTrigger {
    Typing,
    Immediate,
    Refresh,
    FileChange,
}

fn content_search_options(toggles: SearchQueryOptions) -> SearchOptions {
    SearchOptions {
        case_sensitive: toggles.case_sensitive,
        whole_word: toggles.whole_word,
        regex: toggles.regex,
        limit: CONTENT_SEARCH_LIMIT,
        max_files: SEARCH_MAX_FILES,
        timeout_ms: 15_000,
        // VS Code search respects `.gitignore`/`.ignore` and hidden entries by
        // default; VCS metadata and built-in dependency directories still skip.
        use_gitignore: true,
        hidden: true,
        ..SearchOptions::default()
    }
}

pub(crate) fn name_search_options(toggles: SearchQueryOptions) -> SearchOptions {
    SearchOptions {
        case_sensitive: toggles.case_sensitive,
        whole_word: toggles.whole_word,
        regex: toggles.regex,
        fuzzy: toggles.fuzzy_enabled(),
        limit: NAME_SEARCH_LIMIT,
        max_files: SEARCH_MAX_FILES,
        timeout_ms: 8000,
        use_gitignore: true,
        hidden: true,
        ..SearchOptions::default()
    }
}

fn search_status(space: &Space, mode: SearchMode) -> SharedString {
    space.search.status(mode)
}

/// A workspace keeps its own query even when its panel is not mounted.
pub(super) fn subscribe_search_input(
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<DeckApp>,
) -> Subscription {
    cx.subscribe_in(
        input,
        window,
        |this, input, event: &InputEvent, window, cx| {
            if !this.tool_visible
                || this.tool_tab != ToolKind::Search
                || !this
                    .current_space()
                    .is_some_and(|space| &space.search_input == input)
                || input.read(cx).is_composing()
            {
                return;
            }
            match event {
                InputEvent::Change => this.start_search(SearchTrigger::Typing, cx),
                InputEvent::PressEnter { .. } => this.confirm_search(window, cx),
                _ => {}
            }
        },
    )
}

pub(super) fn new_search_input(
    window: &mut Window,
    cx: &mut Context<DeckApp>,
) -> (Entity<InputState>, Subscription) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("搜索文件名…")));
    let sub = subscribe_search_input(&input, window, cx);
    (input, sub)
}

impl DeckApp {
    /// Stop the running search, if any, whenever its query is superseded or
    /// its workspace/host leaves this view. Bumping the generation also
    /// discards a remote result that has already been queued.
    pub(super) fn cancel_search(&mut self) {
        if let Some(cancel) = self.search_cancel.take() {
            cancel.cancel();
        }
        self.search_generation = self.search_generation.wrapping_add(1);
        for space in self.host.spaces.values_mut() {
            space.search.searching = false;
        }
    }

    pub(crate) fn cancel_search_now(&mut self, cx: &mut Context<Self>) {
        self.cancel_search();
        if let Some(space) = self.host.spaces.get_mut(&self.host.active_ws) {
            space.search.cancel();
        }
        self.refresh_search_panel(cx);
    }

    fn confirm_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.current_space() else {
            return;
        };
        if space.search.searched
            && space.search.query
                == space
                    .search_mode
                    .query(&space.search_input.read(cx).value())
            && let Some(panel) = self.tool_panels.get(ToolKind::Search.index())
            && let Some((path, location)) = panel.read(cx).selected_search_target()
        {
            self.open_file_at(&self.host.active_ws.clone(), &path, location, window, cx);
        } else if self.search_cancel.is_none() {
            // Enter during the debounce starts immediately. It never restarts
            // an already dispatched remote request.
            self.start_search(SearchTrigger::Immediate, cx);
        }
    }

    pub(crate) fn refresh_search(&mut self, cx: &mut Context<Self>) {
        self.start_search(SearchTrigger::Refresh, cx);
    }

    pub(super) fn refresh_search_after_changes(
        &mut self,
        batch: &WatchBatch,
        cx: &mut Context<Self>,
    ) {
        if !self.tool_visible || self.tool_tab != ToolKind::Search {
            return;
        }
        let running = self.search_cancel.is_some();
        let Some(space) = self.current_space_mut() else {
            return;
        };
        let search = &mut space.search;
        if search.query.is_empty() || search.cancelled || search.error.is_some() {
            return;
        }
        let relevant = batch.overflow
            || batch
                .tree_paths
                .iter()
                .any(|p| cob_search::affects_search(p))
            || batch.paths.iter().any(|p| {
                cob_search::affects_search(p)
                    && (space.search_mode == SearchMode::Content || cob_search::is_ignore_rule(p))
            });
        if !relevant {
            return;
        }
        // Do not interrupt typing or repeatedly cancel slow SSH requests. The
        // watcher already batches changes, and the host invalidates on arrival.
        if running {
            search.refresh_pending = true;
        } else if search.searched {
            self.start_search(SearchTrigger::FileChange, cx);
        }
    }

    pub(super) fn start_search(&mut self, trigger: SearchTrigger, cx: &mut Context<Self>) {
        if !self.tool_visible || self.tool_tab != ToolKind::Search {
            return;
        }
        let ws_id = self.host.active_ws.clone();
        let Some(space) = self.current_space() else {
            return;
        };
        let mode = space.search_mode;
        let query = mode.query(&space.search_input.read(cx).value()).to_owned();
        if trigger == SearchTrigger::Typing
            && space.search.mode == Some(mode)
            && space.search.query == query
            && (space.search.searching || space.search.searched)
        {
            return;
        }
        let backend = space.backend().cloned();
        let toggles = space.search_options;
        self.cancel_search();
        let generation = self.search_generation;
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        if query.is_empty() {
            space.search.clear();
            self.refresh_search_panel(cx);
            return;
        }
        if trigger == SearchTrigger::FileChange
            && space.search.query == query
            && space.search.mode == Some(mode)
        {
            // Keep the current list usable during a background refresh.
            space.search.searching = true;
            space.search.refresh_pending = false;
        } else {
            space.search.begin(mode, query.clone());
        }
        let Some(backend) = backend else {
            space.search.searching = false;
            space.search.error = Some(tr("工作区正在连接远程文件系统，请稍候…").into());
            self.refresh_search_panel(cx);
            return;
        };
        if trigger == SearchTrigger::Typing {
            self.refresh_search_panel(cx);
            let delay = match (backend.is_remote(), mode) {
                (true, _) => 180,
                (false, SearchMode::Content) => 130,
                (false, SearchMode::Names) => 75,
            };
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(delay))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.search_generation == generation && this.host.active_ws == ws_id {
                        this.start_search(SearchTrigger::Immediate, cx);
                    }
                });
            })
            .detach();
            return;
        }

        let mut options = match mode {
            SearchMode::Names => name_search_options(toggles),
            SearchMode::Content => content_search_options(toggles),
        };
        options.refresh_index = trigger == SearchTrigger::Refresh;
        if let Err(error) = cob_search::validate_query(&query, &options) {
            space.search.searching = false;
            let message = match error {
                cob_search::SearchError::BadRegex(reason) => {
                    let cause = reason
                        .lines()
                        .last()
                        .unwrap_or(&reason)
                        .trim_start_matches("error: ");
                    tr_args("正则表达式无效 · {reason}", &[("reason", cause.to_owned())])
                }
                error => error.to_string(),
            };
            space.search.error = Some(message.into());
            self.refresh_search_panel(cx);
            return;
        }
        let timeout = if !backend.is_remote() {
            Duration::from_millis(options.timeout_ms)
        } else if mode == SearchMode::Names {
            REMOTE_NAME_SEARCH_TIMEOUT
        } else {
            REMOTE_CONTENT_SEARCH_TIMEOUT
        };
        let cancel = Cancellation::new();
        self.search_cancel = Some(cancel.clone());
        self.refresh_search_panel(cx);
        let started = Instant::now();
        cx.spawn(async move |this, cx| {
            if cancel.is_cancelled() {
                return;
            }
            let outcome = match mode {
                SearchMode::Names => backend
                    .find_names(&query, options, timeout, Some(cancel))
                    .resolve()
                    .await
                    .map(|r| SearchOutcome::Names(r.hits, r.truncated, r.timed_out)),
                SearchMode::Content => backend
                    .search_content(&query, options, timeout, Some(cancel))
                    .resolve()
                    .await
                    .map(|r| SearchOutcome::Content(r.files, r.truncated, r.timed_out)),
            }
            .unwrap_or_else(|error| SearchOutcome::Failed(error.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.apply_search_result(&ws_id, generation, outcome, started.elapsed(), cx);
            });
        })
        .detach();
    }

    pub(super) fn apply_search_result(
        &mut self,
        ws_id: &str,
        generation: u64,
        outcome: SearchOutcome,
        elapsed: Duration,
        cx: &mut Context<Self>,
    ) {
        if self.search_generation != generation || self.host.active_ws != ws_id {
            return;
        }
        self.search_cancel = None;
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        space.search.searching = false;
        space.search.searched = true;
        space.search.elapsed = Some(elapsed);
        match outcome {
            SearchOutcome::Names(hits, truncated, timed_out) => {
                space.search.finish_names(hits, truncated, timed_out);
            }
            SearchOutcome::Content(files, truncated, timed_out) => {
                space.search.content = Arc::new(files);
                space.search.truncated = truncated;
                space.search.timed_out = timed_out;
            }
            SearchOutcome::Failed(error) => space.search.error = Some(error.into()),
        }
        if space.search.refresh_pending && space.search.error.is_none() {
            self.start_search(SearchTrigger::FileChange, cx);
        } else {
            self.refresh_search_panel(cx);
        }
    }

    pub(crate) fn set_search_mode(
        &mut self,
        mode: SearchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws_id = self.host.active_ws.clone();
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        if space.search_mode == mode {
            return;
        }
        space.search_mode = mode;
        let input = space.search_input.clone();
        let placeholder = match mode {
            SearchMode::Names => tr("搜索文件名…"),
            SearchMode::Content => tr("搜索文件内容…"),
        };
        input.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx);
            state.focus(window, cx);
        });
        self.start_search(SearchTrigger::Immediate, cx);
        cx.notify();
    }

    pub(crate) fn toggle_search_option(
        &mut self,
        option: SearchToggle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws_id = self.host.active_ws.clone();
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        space.search_options.toggle(option);
        space
            .search_input
            .update(cx, |input, cx| input.focus(window, cx));
        self.start_search(SearchTrigger::Immediate, cx);
        cx.notify();
    }

    pub(super) fn open_search(
        &mut self,
        mode: SearchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_tool_tab(ToolKind::Search, cx);
        if self
            .current_space()
            .is_some_and(|space| space.search_mode != mode)
        {
            self.set_search_mode(mode, window, cx);
        } else if self.tool_visible {
            self.start_search(SearchTrigger::Immediate, cx);
        }
        // Opening a hidden dock dispatches the search once its watcher is ready.
        if !self.tool_visible {
            self.toggle_tool_dock(window, cx);
        }
        if let Some(space) = self.current_space() {
            space.search_input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        }
    }

    pub(crate) fn toggle_files_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tool_tab == ToolKind::Search {
            self.set_tool_tab(ToolKind::Files, cx);
            if let Some(space) = self.current_space() {
                space.files.focus_handle.focus(window, cx);
            }
        } else if let Some(space) = self.current_space() {
            self.open_search(space.search_mode, window, cx);
        }
    }

    pub(super) fn search_tool_data(&self, space: &Space) -> SearchToolData {
        SearchToolData {
            ws_id: self.host.active_ws.clone(),
            input: space.search_input.clone(),
            width: self.tool_width,
            query: space.search.query.clone(),
            mode: space.search_mode,
            options: space.search_options,
            status: search_status(space, space.search_mode),
            searching: space.search.searching,
            elapsed: space.search.elapsed,
            error: space.search.error.clone(),
            hits: space.search.names.clone(),
            files: space.search.content.clone(),
        }
    }

    /// Typing should not rebuild the Git history or copy file-tree snapshots.
    pub(super) fn refresh_search_panel(&self, cx: &mut Context<Self>) {
        if let Some(space) = self.current_space()
            && let Some(panel) = self.tool_panels.get(ToolKind::Search.index())
        {
            let data = self.search_tool_data(space);
            panel.update(cx, |panel, cx| panel.set_search(data, cx));
        }
    }
}

#[cfg(test)]
mod search_options_tests {
    use super::{SearchState, content_search_options, name_search_options};
    use crate::search_model::{SearchMode, SearchQueryOptions};

    #[test]
    fn content_search_reads_gitignore_by_default() {
        assert!(content_search_options(SearchQueryOptions::default()).use_gitignore);
        assert!(name_search_options(SearchQueryOptions::default()).use_gitignore);
    }

    #[test]
    fn search_includes_hidden_entries_like_vscode() {
        assert!(content_search_options(SearchQueryOptions::default()).hidden);
        assert!(name_search_options(SearchQueryOptions::default()).hidden);
    }

    #[test]
    fn search_box_toggles_reach_both_search_modes() {
        let toggles = SearchQueryOptions {
            fuzzy: true,
            case_sensitive: true,
            whole_word: true,
            regex: true,
        };
        for options in [
            content_search_options(toggles),
            name_search_options(toggles),
        ] {
            assert!(options.case_sensitive);
            assert!(options.whole_word);
            assert!(options.regex);
        }
    }

    #[test]
    fn beginning_a_search_drops_the_previous_result_set() {
        let mut state = SearchState::default();
        state.mode = Some(SearchMode::Names);
        state.query = "old".into();
        std::sync::Arc::make_mut(&mut state.names).push(cob_fs::FindHit {
            path: "old.txt".into(),
            name: "old.txt".into(),
            kind: cob_fs::EntryKind::File,
            score: 0,
        });
        state.error = Some("old error".into());

        state.begin(SearchMode::Content, "pvuser".into());

        assert_eq!(state.mode, Some(SearchMode::Content));
        assert_eq!(state.query, "pvuser");
        assert!(state.names.is_empty());
        assert!(state.content.is_empty());
        assert!(state.error.is_none());
        assert!(state.searching);
        assert!(!state.searched);
    }

    #[test]
    fn name_result_flags_reach_the_visible_status() {
        let mut state = SearchState::default();
        state.mode = Some(SearchMode::Names);
        state.query = "needle".into();
        state.searched = true;
        state.finish_names(
            vec![cob_fs::FindHit {
                path: "src/needle.rs".into(),
                name: "needle.rs".into(),
                kind: cob_fs::EntryKind::File,
                score: 0,
            }],
            true,
            true,
        );

        let status = state.status(SearchMode::Names).to_string();
        assert!(status.contains('1'));
        assert!(status.contains(&crate::i18n::tr("（已截断）")));
        assert!(status.contains(&crate::i18n::tr("（超时）")));
    }
}
