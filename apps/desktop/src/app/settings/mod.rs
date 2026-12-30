//! Settings dialog, focus and background requests scoped to one window.
mod view;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cob_agent::{AgentHealth, AgentView, resolve_registry};
use cob_fs::Cancellation;
use gpui_kit::component::{
    IndexPath, WindowExt as _,
    notification::Notification,
    searchable_list::SearchableVec,
    select::{SelectEvent, SelectState},
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::shortcuts::shortcut_can_record;
use super::{DeckApp, Overlay, PaneItem, Space};
use crate::i18n::{tr, tr_args};
use crate::prefs::{self, Prefs};
use crate::server_backend::ServerFs;
use crate::terminal_title_buttons::TerminalTitleButtonEditor;
use crate::updates::{self, UpdateCheck, UpdateDownload};

/// The automatic update check runs once per process. Opening another window
/// must not spend another release API request.
static AUTO_UPDATE_CHECK_STARTED: AtomicBool = AtomicBool::new(false);

type UpdateChannelSelect = SelectState<SearchableVec<&'static str>>;

#[derive(Clone)]
pub(super) struct SettingsAgent {
    pub(super) view: AgentView,
    // Settings can detect extra commands in the project folder. New chats
    // use the host's own executable lookup, outside the project.
    pub(super) chat_available: bool,
}

/// Settings pages in sidebar order; Ctrl+1..8 jump to them.
pub(super) const SETTINGS_PAGE_COUNT: usize = 8;

/// Where the mounted Settings generation should put keyboard focus.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsFocusGoal {
    /// The search box.
    Search,
    /// The page list (keyboard navigation highlight).
    Nav,
    /// The first control of the active page.
    Content,
}

pub(super) fn settings_page_shortcut(keystroke: &gpui_kit::Keystroke) -> Option<usize> {
    if !keystroke.modifiers.control
        || keystroke.modifiers.shift
        || keystroke.modifiers.alt
        || keystroke.modifiers.platform
    {
        return None;
    }
    let digit = keystroke.key.parse::<usize>().ok()?;
    if !(1..=SETTINGS_PAGE_COUNT).contains(&digit) {
        return None;
    }
    Some(digit - 1)
}

pub(super) struct State {
    /// Non-tab-stop anchor at the start of the Settings card, used to enter
    /// its tab order at the search box after the dialog or page changes.
    pub(super) focus: FocusHandle,
    /// gpui-kit 1.1 makes the Settings page list a tab stop between the
    /// search box and the page content. Remember it so content navigation
    /// does not treat the page list as a page control.
    sidebar_focus: Option<FocusHandle>,
    pub(super) open: bool,
    /// Settings page selected by a keyboard page shortcut. The gpui-kit
    /// Settings component keeps its own selection for mouse clicks; a new
    /// generation remounts it on the requested page.
    pub(super) page: usize,
    generation: u64,
    pub(super) connection_rows: Vec<(String, String)>,
    pub(super) reinstalling_server: bool,
    deployed_version: Option<String>,
    status_request: u64,
    /// Page row selected by arrow navigation in Settings. `None` means focus
    /// is owned by GPUI in the search box or the active page.
    pub(super) nav: Option<usize>,
    /// Focus handle of the mounted Settings search box, captured after each
    /// mount so content arrow navigation can stop at its boundary.
    search_focus: Option<(u64, FocusHandle)>,
    /// What the current Settings generation should focus after it paints.
    focus_goal: SettingsFocusGoal,
    /// Generation whose focus goal was last applied.
    focus_applied: Option<u64>,
    /// Resolved agent catalog and the PATH probe result shown in Settings.
    pub(super) agent_views: Vec<SettingsAgent>,
    pub(super) agents_scanning: bool,
    /// Latest background/manual release lookup. This is display-only state;
    /// failures never propagate into the workspace lifecycle.
    update_check: UpdateCheck,
    /// Invalidates a release response after the update source changes.
    update_generation: u64,
    /// Native single-select used by the update channel row.
    update_channel_select: Entity<UpdateChannelSelect>,
    _update_channel_sub: Subscription,
    /// Download state and cancellation for the available release.
    update_download: UpdateDownload,
    /// Invalidates progress events after cancellation or a source change.
    update_download_generation: u64,
    /// Shortcut currently waiting for the next chord in Settings.
    pub(super) recording_shortcut: Option<String>,
    terminal_title_button_editor: Entity<TerminalTitleButtonEditor>,
}

impl State {
    pub(super) fn new(window: &mut Window, cx: &mut Context<DeckApp>) -> Self {
        let update_channel = cx.global::<Prefs>().update_source;
        let update_channel_select = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(vec!["GitHub", "Gitee"]),
                Some(IndexPath::new(match update_channel {
                    updates::UpdateSource::Github => 0,
                    updates::UpdateSource::Gitee => 1,
                })),
                window,
                cx,
            )
        });
        let terminal_title_button_editor = cx.new(|cx| TerminalTitleButtonEditor::new(cx));
        let update_channel_sub = cx.subscribe(
            &update_channel_select,
            |this, _, event: &SelectEvent<SearchableVec<&'static str>>, cx| {
                let SelectEvent::Confirm(Some(value)) = event else {
                    return;
                };
                this.set_update_source(
                    if value.eq_ignore_ascii_case("github") {
                        updates::UpdateSource::Github
                    } else {
                        updates::UpdateSource::Gitee
                    },
                    cx,
                );
            },
        );
        Self {
            focus: cx.focus_handle().tab_stop(false),
            open: false,
            page: 0,
            generation: 0,
            connection_rows: Vec::new(),
            reinstalling_server: false,
            deployed_version: None,
            status_request: 0,
            nav: None,
            search_focus: None,
            sidebar_focus: None,
            focus_goal: SettingsFocusGoal::Search,
            focus_applied: None,
            agent_views: Vec::new(),
            agents_scanning: false,
            update_check: UpdateCheck::Idle,
            update_generation: 0,
            update_channel_select,
            _update_channel_sub: update_channel_sub,
            update_download: UpdateDownload::Idle,
            update_download_generation: 0,
            recording_shortcut: None,
            terminal_title_button_editor,
        }
    }
}

impl DeckApp {
    pub(super) fn check_for_updates_on_startup(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.global::<Prefs>().auto_check_updates
            && !AUTO_UPDATE_CHECK_STARTED.swap(true, Ordering::SeqCst)
        {
            self.check_updates(window, false, cx);
        }
    }

    /// Probe the resolved agent registry for the active host. The settings
    /// list must be populated immediately from the catalog, while PATH and
    /// version checks stay off the render thread.
    fn scan_agents(&mut self, cx: &mut Context<Self>) {
        if self.settings.agents_scanning {
            return;
        }
        self.settings.agents_scanning = true;
        cx.notify();
        let client = self.server_client();
        let registry = resolve_registry(&[], &[]);
        let host_generation = self.host_generation;
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let result = match client {
                Some(client) => client
                    .agent_discover()
                    .await
                    .map(|r| r.agents)
                    .unwrap_or_else(|error| {
                        log::warn!("agent.discover failed: {error}");
                        Vec::new()
                    }),
                None => Vec::new(),
            };
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                this.settings.agent_views = registry
                    .into_iter()
                    .filter_map(|agent| {
                        use cob_server_protocol::AgentHealthDto;
                        let entry = result
                            .iter()
                            .find(|entry| entry.id == agent.definition.id)?;
                        Some(SettingsAgent {
                            chat_available: crate::chat_pane::remote_agent_available(entry)
                                && cob_agent::chat::driver(&entry.id).is_some(),
                            view: AgentView {
                                agent,
                                installed: entry.installed,
                                path: entry.path.as_ref().map(PathBuf::from),
                                version: entry.version.clone(),
                                health: match entry.health {
                                    AgentHealthDto::Ok => AgentHealth::Ok,
                                    AgentHealthDto::Missing => AgentHealth::Missing,
                                    AgentHealthDto::ProbeFailed => AgentHealth::ProbeFailed,
                                },
                            },
                        })
                    })
                    .collect();
                this.settings.agents_scanning = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn rescan_agents(&mut self, cx: &mut Context<Self>) {
        self.settings.agents_scanning = false;
        self.settings.agent_views.clear();
        self.scan_agents(cx);
    }

    fn set_update_source(&mut self, source: updates::UpdateSource, cx: &mut Context<Self>) {
        if cx.global::<Prefs>().update_source == source {
            return;
        }
        if let UpdateDownload::Downloading { cancel, .. } = &self.settings.update_download {
            cancel.cancel();
        }
        self.settings.update_download_generation =
            self.settings.update_download_generation.wrapping_add(1);
        self.settings.update_generation = self.settings.update_generation.wrapping_add(1);
        prefs::update(cx, |prefs| prefs.update_source = source);
        self.settings.update_check = UpdateCheck::Idle;
        self.settings.update_download = UpdateDownload::Idle;
        cx.notify();
    }

    /// Check the selected release host without holding up startup or the UI.
    /// The request has its own timeout, and every transport/API/parse failure
    /// lands in `UpdateCheck::Failed` rather than becoming an application
    /// error.
    fn check_updates(&mut self, window: &mut Window, notify: bool, cx: &mut Context<Self>) {
        if self.settings.update_check.is_checking() {
            return;
        }
        if let UpdateDownload::Downloading { cancel, .. } = &self.settings.update_download {
            cancel.cancel();
        }
        self.settings.update_download_generation =
            self.settings.update_download_generation.wrapping_add(1);
        self.settings.update_download = UpdateDownload::Idle;
        let source = cx.global::<Prefs>().update_source;
        self.settings.update_generation = self.settings.update_generation.wrapping_add(1);
        let generation = self.settings.update_generation;
        self.settings.update_check = UpdateCheck::Checking;

        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let result = updates::check(source).await;
            let _ = tx.send(result).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.settings.update_generation != generation {
                    return;
                }
                if notify {
                    match &result {
                        UpdateCheck::UpToDate { version, .. } => {
                            window.push_notification(
                                Notification::success(tr_args(
                                    "当前已是最新版本（{version}）",
                                    &[("version", version.clone())],
                                )),
                                cx,
                            );
                        }
                        UpdateCheck::Failed => {
                            window.push_notification(
                                Notification::error(tr("检查更新失败，请稍后重试")),
                                cx,
                            );
                        }
                        _ => {}
                    }
                }
                this.settings.update_check = result;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn start_update_download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(release) = self.settings.update_check.available_release().cloned() else {
            return;
        };
        let Some(asset) = release.asset.clone() else {
            cx.open_url(&release.url);
            return;
        };
        let version = release.version;
        let cancel = Cancellation::new();
        self.settings.update_download_generation =
            self.settings.update_download_generation.wrapping_add(1);
        let generation = self.settings.update_download_generation;
        self.settings.update_download = UpdateDownload::Downloading {
            progress: 0,
            cancel: cancel.clone(),
        };

        let (tx, rx) = async_channel::bounded(16);
        crate::runtime::runtime().spawn(async move {
            updates::download_asset(asset, prefs::updates_dir(), cancel, tx).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.settings.update_download_generation != generation {
                        return;
                    }
                    match event {
                        updates::DownloadEvent::Progress(progress) => {
                            if let UpdateDownload::Downloading {
                                progress: current, ..
                            } = &mut this.settings.update_download
                            {
                                *current = progress;
                                cx.notify();
                            }
                        }
                        updates::DownloadEvent::Finished(path) => {
                            this.settings.update_download = UpdateDownload::Downloaded {
                                version: version.clone(),
                                path,
                            };
                            window.push_notification(
                                Notification::success(tr_args(
                                    "版本 {version} 下载完成",
                                    &[("version", version.clone())],
                                )),
                                cx,
                            );
                            cx.notify();
                        }
                        updates::DownloadEvent::Failed(error) => {
                            log::warn!("update download failed: {error}");
                            this.settings.update_download = UpdateDownload::Failed {
                                version: version.clone(),
                            };
                            window.push_notification(
                                Notification::error(tr("下载更新失败，请稍后重试")),
                                cx,
                            );
                            cx.notify();
                        }
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn cancel_update_download(&mut self, cx: &mut Context<Self>) {
        let UpdateDownload::Downloading { cancel, .. } = &self.settings.update_download else {
            return;
        };
        cancel.cancel();
        self.settings.update_download_generation =
            self.settings.update_download_generation.wrapping_add(1);
        self.settings.update_download = UpdateDownload::Idle;
        cx.notify();
    }

    fn install_downloaded_update(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let titles = self.dirty_editor_titles(cx);
        if titles.is_empty() {
            self.launch_downloaded_update(path, window, cx);
            return;
        }
        let risk = self.window_close_risk(cx);

        self.pending_install = Some(path);
        self.pending_window_close = true;
        window.close_dialog(cx);
        let view = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.confirm_window_close(titles, risk, window, cx);
            });
        });
    }

    pub(super) fn launch_downloaded_update(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_install = None;
        self.pending_window_close = false;
        match crate::platform::launch_file(&path) {
            Ok(()) => {
                self.kill_all_sessions(cx);
                cx.quit();
            }
            Err(error) => {
                log::warn!("launch update installer {}: {error}", path.display());
                window.push_notification(Notification::error(tr("无法启动更新安装程序")), cx);
                cx.notify();
            }
        }
    }

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.open = true;
        self.settings.page = 0;
        self.refresh_connection_status(cx);
        self.settings.generation = self.settings.generation.wrapping_add(1);
        self.reset_settings_keyboard_state();
        self.settings.recording_shortcut = None;
        self.drop_palette();
        self.workspace_picker = None;
        self.scan_agents(cx);
        self.show_overlay(Overlay::Settings, window, cx);
        self.schedule_settings_focus(window, cx);
        cx.notify();
    }

    pub(super) fn reset_settings_keyboard_state(&mut self) {
        self.settings.nav = None;
        self.settings.search_focus = None;
        self.settings.sidebar_focus = None;
        self.settings.focus_goal = SettingsFocusGoal::Search;
        self.settings.focus_applied = None;
    }

    /// Focus work has to wait for the Settings element to render its new
    /// keyed state: the card is drawn on the frame after the request, and the
    /// new tab stops are only in the rendered frame after that. The first
    /// callback queues the second one, which applies the focus goal.
    fn schedule_settings_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let generation = self.settings.generation;
        window.on_next_frame(move |window, _cx| {
            let weak = weak.clone();
            window.on_next_frame(move |window, cx| {
                let _ = weak.update(cx, |app, cx| {
                    if app.settings.open && app.settings.generation == generation {
                        app.apply_settings_focus(window, cx);
                    }
                });
            });
        });
    }

    fn apply_settings_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = self.settings.focus.clone();
        anchor.focus(window, cx);
        match self.settings.focus_goal {
            SettingsFocusGoal::Search => {
                window.focus_next(cx);
                self.remember_settings_search(window, cx);
            }
            SettingsFocusGoal::Nav => {
                // Capture the search box handle for content boundary checks
                // while keeping focus on the non-tab-stop anchor.
                window.focus_next(cx);
                self.remember_settings_search(window, cx);
                anchor.focus(window, cx);
            }
            SettingsFocusGoal::Content => {
                window.focus_next(cx);
                self.remember_settings_search(window, cx);
                // gpui-kit 1.1 makes the Settings page list a keyboard tab
                // stop between the search box and the page content.
                window.focus_next(cx);
                self.settings.sidebar_focus = window.focused(cx);
                window.focus_next(cx);
            }
        }
        self.settings.focus_applied = Some(self.settings.generation);
        cx.notify();
    }

    fn remember_settings_search(&mut self, window: &Window, cx: &App) {
        self.settings.search_focus = window
            .focused(cx)
            .map(|handle| (self.settings.generation, handle));
    }

    pub(super) fn settings_search_focus_handle(&self) -> Option<FocusHandle> {
        self.settings
            .search_focus
            .as_ref()
            .filter(|(generation, _)| *generation == self.settings.generation)
            .map(|(_, handle)| handle.clone())
    }

    /// Whether keyboard focus is on a control of the active Settings page
    /// (not the search box, the card anchor or a popup outside the card).
    pub(super) fn settings_content_focused(&self, window: &Window, cx: &App) -> bool {
        let Some(focused) = window.focused(cx) else {
            return false;
        };
        focused != self.settings.focus
            && focused.tab_stop
            && Some(&focused) != self.settings_search_focus_handle().as_ref()
            && self.settings.sidebar_focus.as_ref() != Some(&focused)
            && self.settings.focus.contains_focused(window, cx)
    }

    /// Select a Settings page in the sidebar with the arrow keys. The
    /// gpui-kit Settings owns its selection, so a fresh generation mounts it
    /// at `page` and the sidebar active state follows the keyboard.
    fn enter_settings_nav(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        let page = page.min(SETTINGS_PAGE_COUNT - 1);
        self.settings.nav = Some(page);
        self.settings.page = page;
        self.settings.generation = self.settings.generation.wrapping_add(1);
        self.settings.focus_goal = SettingsFocusGoal::Nav;
        self.settings.focus_applied = None;
        self.settings.search_focus = None;
        self.settings.focus.focus(window, cx);
        self.schedule_settings_focus(window, cx);
        cx.notify();
    }

    fn leave_settings_nav_for_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.nav = None;
        self.settings.focus_goal = SettingsFocusGoal::Search;
        if self.settings.focus_applied == Some(self.settings.generation) {
            self.apply_settings_focus(window, cx);
        } else {
            // The pending mount callback will apply the new goal.
            self.settings.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn enter_settings_content(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.nav.take().is_none() {
            return;
        }
        self.settings.focus_goal = SettingsFocusGoal::Content;
        if self.settings.focus_applied == Some(self.settings.generation) {
            self.apply_settings_focus(window, cx);
        } else {
            // The pending mount callback will apply the new goal.
            cx.notify();
        }
    }

    /// Move focus to the next or previous control on the active Settings
    /// page, staying inside the page (the search box and dialog chrome are
    /// boundaries, not neighbors).
    fn move_settings_content_focus(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = window.focused(cx);
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        if !self.settings_content_focused(window, cx) {
            if let Some(handle) = before {
                handle.focus(window, cx);
            }
        }
    }

    /// Keyboard handling for the Settings page list and page content.
    /// Tab and arrow keys move through the page list while it is selected;
    /// in the content, Tab and Enter keep their native component behavior.
    /// Returns true when the keystroke was consumed.
    fn settings_key_navigation(
        &mut self,
        keystroke: &gpui_kit::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = keystroke.key.to_ascii_lowercase();
        let unmodified = !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform;
        let plain = unmodified && !keystroke.modifiers.shift;

        if self.settings.nav.is_some() && !self.settings.focus.is_focused(window) {
            self.settings.nav = None;
            cx.notify();
        }

        if let Some(page) = self.settings.nav {
            if unmodified && key == "tab" {
                if keystroke.modifiers.shift {
                    if page > 0 {
                        self.enter_settings_nav(page - 1, window, cx);
                    } else {
                        self.leave_settings_nav_for_search(window, cx);
                    }
                } else if page + 1 < SETTINGS_PAGE_COUNT {
                    self.enter_settings_nav(page + 1, window, cx);
                } else {
                    self.enter_settings_content(window, cx);
                }
                return true;
            }
            if !plain {
                return false;
            }
            match key.as_str() {
                "down" => {
                    let next = if page + 1 < SETTINGS_PAGE_COUNT {
                        page + 1
                    } else {
                        0
                    };
                    self.enter_settings_nav(next, window, cx);
                    return true;
                }
                "up" => {
                    let prev = if page > 0 {
                        page - 1
                    } else {
                        SETTINGS_PAGE_COUNT - 1
                    };
                    self.enter_settings_nav(prev, window, cx);
                    return true;
                }
                "home" => {
                    self.enter_settings_nav(0, window, cx);
                    return true;
                }
                "end" => {
                    self.enter_settings_nav(SETTINGS_PAGE_COUNT - 1, window, cx);
                    return true;
                }
                "enter" | "right" => {
                    self.enter_settings_content(window, cx);
                    return true;
                }
                "left" => return true,
                _ => {}
            }
            return false;
        }

        let search_focused = self
            .settings_search_focus_handle()
            .is_some_and(|handle| handle.is_focused(window));
        if search_focused {
            if plain && key == "left" {
                let query_empty = window
                    .focused_input(cx)
                    .is_some_and(|input| input.value(cx).is_empty());
                if query_empty {
                    let page = self.settings.page;
                    self.enter_settings_nav(page, window, cx);
                    return true;
                }
            }
            if plain && key == "tab" {
                let query_empty = window
                    .focused_input(cx)
                    .is_some_and(|input| input.value(cx).is_empty());
                if query_empty {
                    self.enter_settings_nav(0, window, cx);
                    return true;
                }
                if !keystroke.modifiers.shift {
                    // Skip the Settings page list, which gpui-kit 1.1 puts
                    // between the search box and the page content in the tab
                    // order. Tab from a filtered search still enters the
                    // matching content first.
                    window.focus_next(cx);
                    self.settings.sidebar_focus = window.focused(cx);
                    window.focus_next(cx);
                    cx.notify();
                    return true;
                }
            }
            return false;
        }

        if plain && self.settings_content_focused(window, cx) {
            match key.as_str() {
                "left" => {
                    let page = self.settings.page;
                    self.enter_settings_nav(page, window, cx);
                    return true;
                }
                "up" => {
                    self.move_settings_content_focus(false, window, cx);
                    return true;
                }
                "down" => {
                    self.move_settings_content_focus(true, window, cx);
                    return true;
                }
                _ => {}
            }
        }

        false
    }

    pub(super) fn refresh_connection_status(&mut self, cx: &mut Context<Self>) {
        self.settings.status_request = self.settings.status_request.wrapping_add(1);
        let request = self.settings.status_request;
        self.settings.deployed_version = None;
        cx.notify();
        let space = self.current_space();
        let terminal = space
            .and_then(Space::active_pane)
            .and_then(PaneItem::terminal)
            .map(|pane| pane.read(cx).transport_label())
            .unwrap_or_else(|| tr("当前面板不是终端"));
        let mut rows = vec![
            (
                "CobDeck".to_string(),
                format!(
                    "{} · {} / {}",
                    cob_brand::VERSION,
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ),
            ),
            (tr("当前终端"), terminal),
        ];
        let Some(remote) = &self.remote else {
            rows.push((
                tr("工作区服务"),
                if self.is_remote() {
                    tr("未连接")
                } else {
                    tr("本地工作区")
                },
            ));
            self.settings.connection_rows = rows;
            return;
        };
        rows.push((
            "SSH".into(),
            if remote.control.is_connected_now() {
                remote.label()
            } else {
                tr("未连接")
            },
        ));
        let generation = self.host_generation;
        if remote.control.is_connected_now() {
            let control = remote.control.clone();
            let home = remote.home.clone();
            let probe = crate::runtime::runtime().spawn(async move {
                crate::remote_server::deployed_version(&control, &home).await
            });
            cx.spawn(async move |this, cx| {
                let result = probe.await;
                let _ = this.update(cx, |app, cx| {
                    if app.host_generation == generation
                        && app.settings.status_request == request
                        && app.settings.open
                    {
                        app.settings.deployed_version = Some(match result {
                            Ok(Ok(version)) => version,
                            _ => tr("未检测到可用的当前版本"),
                        });
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        let Some(client) = remote
            .client
            .clone()
            .filter(|client| !client.is_closed())
            .or_else(|| {
                space
                    .and_then(|s| s.backend.as_ref())
                    .map(ServerFs::client)
                    .filter(|c| !c.is_closed())
            })
        else {
            rows.push((
                tr("工作区服务"),
                if space.is_some_and(|s| s.backend_connecting) {
                    tr("正在准备")
                } else {
                    tr("服务不可用")
                },
            ));
            self.settings.connection_rows = rows;
            return;
        };
        if client.is_session_host() {
            rows.push((
                "Session Host".into(),
                client.welcome().server_version.clone(),
            ));
        }
        let Some(service) = client.workspace_channel() else {
            rows.push((tr("运行中版本"), tr("Server 未运行")));
            self.settings.connection_rows = rows;
            return;
        };
        use crate::remote_server::{UpgradeState, upgrade_state};
        let welcome = service.welcome();
        rows.push((tr("运行中版本"), welcome.server_version.clone()));
        let status = match upgrade_state(&welcome.server_version, &welcome.capabilities) {
            UpgradeState::Current => tr("版本一致"),
            UpgradeState::Newer => tr("服务端版本较新，保留当前服务"),
            UpgradeState::Unknown => tr("无法识别运行中版本"),
            UpgradeState::Legacy => tr("旧服务不支持自动升级，请保存会话后重启服务"),
            UpgradeState::Pending => tr("等待服务空闲后升级"),
        };
        rows.push((tr("升级状态"), status));
        self.settings.connection_rows = rows.clone();
        self.settings
            .connection_rows
            .push(("Server RPC".into(), tr("连接中")));
        let ws = self.active_ws.clone();
        let probe = crate::runtime::runtime().spawn(async move {
            let started = std::time::Instant::now();
            // Only limit the UI wait. Let the client clean up its pending RPC on timeout.
            let health = tokio::spawn(async move { client.health().await });
            let result = tokio::time::timeout(Duration::from_secs(3), health).await;
            (result, started.elapsed().as_millis())
        });
        cx.spawn(async move |this, cx| {
            let result = probe.await;
            let _ = this.update(cx, |app, cx| {
                if app.host_generation != generation
                    || app.active_ws != ws
                    || app.settings.status_request != request
                    || !app.settings.open
                {
                    return;
                }
                match result {
                    Ok((Ok(Ok(Ok(info))), ms)) => {
                        rows.push((
                            "Server RPC".into(),
                            format!("{} · {} · {ms} ms", tr("已响应"), info.status),
                        ));
                        rows.push((
                            tr("服务端平台"),
                            format!("{} / {}", info.platform.os, info.platform.arch),
                        ));
                        rows.push((tr("协议版本"), info.protocol_version.to_string()));
                        rows.push((tr("运行时间（秒）"), (info.uptime_ms / 1000).to_string()));
                    }
                    Ok((Err(_), _)) => rows.push(("Server RPC".into(), tr("健康检查超时"))),
                    Ok((Ok(Ok(Err(error))), _)) => rows.push((
                        "Server RPC".into(),
                        format!("{} · {error}", tr("健康检查失败")),
                    )),
                    Ok((Ok(Err(_)), _)) | Err(_) => {
                        rows.push(("Server RPC".into(), tr("健康检查失败")))
                    }
                }
                app.settings.connection_rows = rows;
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn settings_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("v1-settings-card")
            .debug_selector(|| "v1-settings-card".into())
            .key_context("SettingsCard")
            .track_focus(&self.settings.focus)
            .occlude()
            .w_full()
            .h(px(600.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.settings.nav.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(view::settings_view(
                cx.entity().downgrade(),
                {
                    let mut rows = self.settings.connection_rows.clone();
                    if self
                        .remote
                        .as_ref()
                        .is_some_and(|r| r.control.is_connected_now())
                    {
                        let version = self
                            .settings
                            .deployed_version
                            .clone()
                            .unwrap_or_else(|| tr("检测中…"));
                        rows.insert(rows.len().min(3), (tr("已部署版本"), version));
                    }
                    rows
                },
                &self.settings,
            ))
    }

    pub(super) fn handle_settings_shortcut(
        &mut self,
        keystroke: &gpui_kit::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(action) = self.settings.recording_shortcut.clone() {
            let key = keystroke.key.to_ascii_lowercase();
            if key == "escape" {
                self.settings.recording_shortcut = None;
            } else if matches!(key.as_str(), "backspace" | "delete")
                && !keystroke.modifiers.control
                && !keystroke.modifiers.alt
                && !keystroke.modifiers.platform
            {
                prefs::set_shortcut(cx, action, String::new());
                self.settings.recording_shortcut = None;
            } else if shortcut_can_record(keystroke) {
                prefs::set_shortcut(cx, action, prefs::format_shortcut(keystroke));
                self.settings.recording_shortcut = None;
            }
            cx.notify();
            return true;
        }
        if let Some(page) = settings_page_shortcut(keystroke) {
            self.settings.page = page;
            self.settings.generation = self.settings.generation.wrapping_add(1);
            self.reset_settings_keyboard_state();
            self.schedule_settings_focus(window, cx);
            cx.notify();
            return true;
        }
        self.settings_key_navigation(keystroke, window, cx)
    }
}
