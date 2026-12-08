//! Terminal panes: tabs, splits, focus and shell environment.
//!
//! Child module of `app`. Methods were moved out of `app.rs` mechanically and
//! still take `CobDeckApp`; they share the state defined in the parent module.

use super::*;

use crate::fs_service::{FilesService, FilesServiceRef};

impl CobDeckApp {
    pub(super) fn active_pane(&self) -> Option<&PaneRuntime> {
        let tab = self.layout.active()?;
        tab.active_pane
            .as_deref()
            .and_then(|pane_id| self.panes.get(pane_id))
    }

    /// Keep the root shell in sync with a terminal view.
    ///
    /// `SessionEvent::Meta` is drained by the terminal view, which notifies
    /// only itself; the sidebar (agent list, labels, status dots) is painted by
    /// the root view. Without this subscription an agent that starts after the
    /// pane was opened never shows up until some unrelated interaction
    /// repaints the window.
    ///
    /// `TerminalViewEvent::Activated` is a mouse press inside the terminal
    /// area (not on the header). The view already focused itself; the shell
    /// still has to make the pane the layout's active one, or the
    /// FILES/SEARCH/GIT panels keep following the pane the user left.
    pub(super) fn subscribe_terminal_events(
        &self,
        pane_id: &str,
        view: &Entity<TerminalView>,
        cx: &mut Context<Self>,
    ) -> gpui::Subscription {
        let pane_id = pane_id.to_string();
        cx.subscribe(
            view,
            move |app, _view, event: &TerminalViewEvent, cx| match event {
                TerminalViewEvent::MetaChanged => cx.notify(),
                TerminalViewEvent::Activated => app.activate_pane_from_view(&pane_id, cx),
                TerminalViewEvent::ShowContextMenu {
                    x,
                    y,
                    viewport_width,
                    viewport_height,
                } => {
                    app.activate_pane_from_view(&pane_id, cx);
                    if let Some(tab_id) = Self::clicked_pane_tab(&app.layout, &pane_id) {
                        app.open_context_menu_at_viewport(
                            ContextMenuTarget::Pane {
                                tab_id,
                                pane_id: pane_id.clone(),
                            },
                            *x,
                            *y,
                            *viewport_width,
                            *viewport_height,
                            cx,
                        );
                    }
                }
                TerminalViewEvent::Zoom(_)
                | TerminalViewEvent::Exited(_)
                | TerminalViewEvent::Error
                | TerminalViewEvent::RestartRequested => cx.notify(),
            },
        )
    }

    /// Whether keyboard focus currently sits in a terminal pane. A click
    /// focuses the view before its `Activated` event has updated the layout,
    /// so the focus handles are the direct answer; the layout is not.
    pub(super) fn terminal_has_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        self.panes
            .values()
            .any(|pane| pane.view.read(cx).owns_keyboard(window, cx))
    }

    /// Tie each pane's frame publishing to what is actually on screen.
    ///
    /// A pane in a background tab still owns a live session; without this its
    /// actor builds a full viewport snapshot (and a wake) every frame interval
    /// for a picture nobody paints. The command is only sent when the state
    /// flips, so a settled layout costs one comparison per pane per frame.
    pub(super) fn sync_pane_visibility(&mut self) {
        let tab = self.layout.active();
        let zoomed = tab.and_then(|tab| tab.zoomed_pane());
        // A fullscreen editor covers the whole window; no pane is painted.
        let covered = self.editor_fullscreen;
        for (pane_id, pane) in self.panes.iter_mut() {
            let visible = !covered
                && match (tab, zoomed) {
                    (_, Some(zoomed)) => pane_id == zoomed,
                    (Some(tab), None) => tab.contains(pane_id),
                    (None, None) => false,
                };
            if pane.visible != visible {
                pane.visible = visible;
                pane.session.set_visible(visible);
            }
            // A pane on screen has been looked at: its finished result no
            // longer needs to raise a workspace count. Background tabs and
            // stashed workspaces keep the latch until they are shown.
            if visible && pane.session.meta().finished_unread {
                pane.session.mark_seen();
            }
        }
    }

    /// Whether a dialog or the command palette is capturing keys, in which
    /// case editor navigation shortcuts should leave the keys alone.
    pub(super) fn modal_is_open(&self) -> bool {
        self.keyboard_owner().is_modal()
    }

    /// The single authority for keyboard ownership. Flags are packed into
    /// [`ModalSurfaces`], whose `owner` keeps the priority order; it must
    /// match the early returns in `app/keys.rs` so the surface that handles a
    /// key is the one reported here. Every dialog, menu and popup must be
    /// listed here and nowhere else.
    pub(super) fn keyboard_owner(&self) -> KeyboardOwner {
        ModalSurfaces {
            startup_remote: self.startup_remote.is_some(),
            app_close: self.pending_app_close,
            terminal_close: self.pending_terminal_close.is_some(),
            palette: self.palette_open,
            settings_reset: self.pending_settings_reset.is_some(),
            // Recording is a sub-state of the settings dialog: the row that
            // starts it only exists there. A recorder without its dialog must
            // never own the keyboard or claim a full-window scrim, or a
            // dialog closed mid-recording leaves an invisible modal that hides
            // the shell on a software renderer.
            shortcut_recording: self.show_settings && self.recording_shortcut.is_some(),
            agent_explain: self.agent_explain_open,
            discard: self.pending_discard.is_some(),
            move_conflict: self.pending_move_conflict.is_some(),
            workspace_close: self.pending_workspace_close.is_some(),
            host_action: self.pending_host_action.is_some(),
            new_tab_input: self.new_tab_input.is_some(),
            ssh_delete: self.pending_ssh_delete.is_some(),
            ssh_picker: self.show_ssh_picker,
            ssh_form: self.show_ssh,
            workspace_input: self.workspace_input.is_some(),
            inline_file_edit: self.columns.files_ui.inline_file_edit.borrow().is_some(),
            file_dialog: self.file_dialog.is_some(),
            context_menu: self.context_menu.is_some(),
            custom_agent_form: self.custom_agent_form.is_some(),
            rename: self.rename.is_some(),
            settings_dropdown: self.settings_dropdown.is_some(),
            settings: self.show_settings,
            branch_input: self.branch_input.is_some(),
        }
        .owner()
    }

    pub(super) fn active_ids(&self) -> Option<(String, String)> {
        let tab = self.layout.active()?;
        let pane = tab.active_pane.clone()?;
        Some((tab.id.clone(), pane))
    }

    fn layout_id_is_live(&self, id: &str) -> bool {
        let contains = |layout: &Layout| {
            layout.tabs.iter().any(|tab| {
                tab.id == id
                    || tab.contains(id)
                    || tab.split_ids().into_iter().any(|split| split == id)
            })
        };
        contains(&self.layout) || self.spaces.values().any(|space| contains(&space.layout))
    }

    pub(super) fn fresh_layout_id(&self, prefix: char) -> String {
        loop {
            let id = ids::new_layout_id(prefix);
            if !self.layout_id_is_live(&id) {
                return id;
            }
            log::error!("discarded duplicate generated layout id: {id}");
        }
    }

    pub(super) fn fresh_pane_id(&self) -> String {
        loop {
            let id = self.fresh_layout_id('p');
            if !self.panes.contains_key(&id)
                && !self.pending_panes.contains(&id)
                && !self
                    .spaces
                    .values()
                    .any(|space| space.panes.contains_key(&id))
            {
                return id;
            }
            log::error!("discarded occupied generated pane id: {id}");
        }
    }

    /// Borrow the active workspace's remote file backend.
    ///
    /// The backend is workspace-scoped: `ensure_remote_workspace` hands every
    /// pane of a remote workspace the same `RemoteFs`. Resolving it from the
    /// active pane alone made a split whose SSH shell was still connecting
    /// (reserved in the layout, but not yet in `panes`) look like a
    /// workspace-level reconnect, blanking FILES/SEARCH/GIT for the whole
    /// handshake. The active pane is a preference only; every pane in one
    /// workspace holds the same instance.
    ///
    /// Render paths must use this: `workspace_remote()` hands out a clone, and
    /// a clone per painted frame is pure waste on a remote window.
    pub(super) fn workspace_remote_ref(&self) -> Option<&RemoteFs> {
        pick_workspace_remote(
            self.active_pane().and_then(|pane| pane.remote_fs.as_ref()),
            self.panes
                .values()
                .filter_map(|pane| pane.remote_fs.as_ref()),
        )
    }

    pub(super) fn workspace_remote(&self) -> Option<RemoteFs> {
        self.workspace_remote_ref().cloned()
    }

    /// The active workspace's file backend, local or remote.
    ///
    /// Handlers use this instead of reading `self.fs` and `workspace_remote`
    /// separately: the backend choice and the result normalization live in
    /// [`crate::fs_service::FilesService`].
    pub(super) fn files_service(&self) -> Option<FilesService> {
        self.files_service_for(self.workspace_remote())
    }

    /// Borrowed backend for render paths.
    ///
    /// `files_service()` owns (and therefore clones) a `RemoteFs`; the FILES
    /// panel only needs the backend identity and the root display, so painting
    /// it must not allocate a copy of the root every frame.
    pub(super) fn files_service_ref(&self) -> Option<FilesServiceRef<'_>> {
        match self.workspace_remote_ref() {
            Some(remote) => Some(FilesServiceRef::Remote(remote)),
            None => self.fs.as_ref().map(FilesServiceRef::Local),
        }
    }

    /// The backend for an already-open tab: its `remote` marker wins, because
    /// the active pane may have changed while the tab stayed open.
    pub(super) fn files_service_for(&self, remote: Option<RemoteFs>) -> Option<FilesService> {
        match remote {
            Some(remote) => Some(FilesService::Remote(remote)),
            None => self.fs.clone().map(FilesService::Local),
        }
    }

    /// The active workspace's remote Git target.
    ///
    /// Like the file backend this is workspace-scoped: the root is the
    /// workspace's remote root, and any pane of the workspace can carry the
    /// control channel. A pending split therefore keeps the GIT panel on the
    /// workspace's repository instead of clearing it until the shell lands.
    pub(super) fn workspace_remote_git(&self) -> Option<RemoteGit> {
        let control = self
            .active_pane()
            .and_then(|pane| pane.ssh_control.clone())
            .or_else(|| {
                self.panes
                    .values()
                    .find_map(|pane| pane.ssh_control.clone())
            })?;
        // The backend's root is the server-canonical path, so Git, search and
        // drag-to-terminal agree even when the workspace was opened through a
        // symlink. A pane's remembered root and the workspace string are
        // fallbacks for the moment before the backend exists.
        let root = self
            .workspace_remote_ref()
            .map(|fs| fs.root().to_string())
            .or_else(|| {
                self.panes
                    .values()
                    .find_map(|pane| pane.remote_root.clone())
            })
            .or_else(|| self.remote_root_string())?;
        Some(RemoteGit { control, root })
    }

    /// Directory a new local shell should start in.
    ///
    /// Every tab belongs to the active workspace, so the workspace root wins
    /// even when the pane a split starts from was launched elsewhere. Saved
    /// layouts used to keep whatever directory the app happened to run in, so
    /// preferring the pane's own directory would keep resurrecting that stale
    /// path. Without an active workspace, use the pane directory when a
    /// restored layout has one, otherwise start a new shell in home.
    pub(super) fn shell_cwd(&self, pane_cwd: Option<PathBuf>) -> Option<PathBuf> {
        preferred_shell_cwd(
            self.workspaces.active_local_root().map(Path::to_path_buf),
            pane_cwd,
            dirs::home_dir().or_else(|| std::env::current_dir().ok()),
        )
    }

    /// Tell a local shell where the app's writable state lives. PSReadLine
    /// keeps its history under `%APPDATA%`, which sandboxed or policy-restricted
    /// launches cannot write, and then prints a history error after every
    /// command; the shell moves history here when its default path is denied.
    pub(super) fn shell_env(&self) -> Vec<(String, String)> {
        self.state_path
            .parent()
            .map(|dir| {
                vec![(
                    cob_brand::STATE_DIR_ENV.to_string(),
                    dir.to_string_lossy().into_owned(),
                )]
            })
            .unwrap_or_default()
    }

    pub(super) fn spawn_local_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.spawn_local_tab_named(None, window, cx)
    }

    pub(super) fn spawn_local_tab_named(
        &mut self,
        name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.is_remote() {
            return self.spawn_remote_tab_named(name, cx);
        }
        let cwd = self.shell_cwd(self.active_pane().and_then(|pane| pane.cwd.clone()));
        match self.spawn_local_pane(window, cx, cwd) {
            Ok(pane_id) => {
                // New tabs are numbered like Herdr ("1", "2", ...); the
                // shell label belongs to the pane, not the tab. A name typed
                // in the new-tab dialog still wins.
                let title = name
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| self.next_tab_name());
                let tab_id = self.fresh_layout_id('t');
                self.layout
                    .add_tab(TabLayout::new(tab_id, title, pane_id.clone()));
                self.focus_pending = Some(pane_id);
                self.error = None;
                self.persist_layouts(cx);
                cx.notify();
                true
            }
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                false
            }
        }
    }

    pub(super) fn next_tab_name(&self) -> String {
        next_numbered_title(self.layout.tabs.iter().map(|tab| tab.title.as_str()))
    }

    pub(super) fn open_new_tab_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default_name = self.next_tab_name();
        let input =
            cx.new(|cx| TextField::new(default_name, "tab name", false, cx).select_all_on_type());
        let focus = input.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        self.new_tab_input = Some(input);
        cx.notify();
    }

    pub(super) fn commit_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.new_tab_input.clone() else {
            return;
        };
        let typed = input.read(cx).value().trim().to_string();
        let name = if typed.is_empty() {
            self.next_tab_name()
        } else {
            typed
        };
        if self.spawn_local_tab_named(Some(name), window, cx) {
            self.new_tab_input = None;
        }
        cx.notify();
    }

    pub(super) fn spawn_local_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        cwd: Option<PathBuf>,
    ) -> Result<String, String> {
        let config = self.local_session_config(cwd);
        self.spawn_pane_config(window, cx, config)
    }

    /// Build the config for a local session. Split keeps this on the UI thread
    /// but starts the PTY elsewhere; keeping the config construction pure makes
    /// the two paths use the same environment, prompt and agent registry.
    pub(super) fn local_session_config(&self, cwd: Option<PathBuf>) -> SessionConfig {
        let cwd = cwd.or_else(|| self.shell_cwd(None));
        SessionConfig {
            cwd,
            env: self.shell_env(),
            cols: 100,
            rows: 28,
            label: String::new(),
            agents: Some(resolve_registry(
                &self.settings.agents,
                &self.settings.disabled_agents,
            )),
            process_poll: self.process_poll(),
            ..SessionConfig::default()
        }
    }

    /// Local process probes open every process and read command lines; on a
    /// machine that already rasterizes the window on the CPU that competes with
    /// the UI for the few available cores. Agent badges tolerate a slower poll.
    pub(super) fn process_poll(&self) -> std::time::Duration {
        if crate::gpu::is_software() {
            std::time::Duration::from_secs(2)
        } else {
            cob_session::PROCESS_POLL
        }
    }

    pub(super) fn spawn_pane_config(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        mut config: SessionConfig,
    ) -> Result<String, String> {
        let program = config.program.clone();
        let args = config.args.clone();
        let cwd = config.cwd.clone();
        config.palette = self.theme.terminal();
        let handle = Arc::new(spawn_local(config).map_err(|error| format!("{error:#}"))?);
        let pane_id = self.install_local_pane(cx, handle, cwd, program, args);
        if let Some(pane) = self.panes.get(&pane_id) {
            let focus = pane.view.read(cx).focus_handle().clone();
            window.focus(&focus, cx);
        }
        Ok(pane_id)
    }

    /// Insert an already-started local session as a pane. The caller decides
    /// where it goes and what has focus; the async split path focuses it via
    /// `focus_pending` on the next frame.
    fn install_local_pane(
        &mut self,
        cx: &mut Context<Self>,
        handle: Arc<SessionHandle>,
        cwd: Option<PathBuf>,
        program: Option<String>,
        args: Vec<String>,
    ) -> String {
        let title = self.unique_title(handle.label());
        let kind = handle.kind();
        let search_placeholder = self.tr("search…", "搜索…");
        let history = self.command_history.clone();
        // A software rasterizer cannot show 125 frames per second; slow the
        // publish cadence before the pane produces its first flood.
        handle.set_frame_interval(crate::gpu::frame_interval());
        let pane_id = self.fresh_pane_id();
        let config = TerminalConfig {
            history,
            search_placeholder: search_placeholder.into(),
            restart_on_enter: false,
            shortcut: None,
        };
        let view = cx.new(|cx| TerminalView::new(handle.clone(), config, cx));
        let subscription = self.subscribe_terminal_events(&pane_id, &view, cx);
        let style = self.terminal_style(cx);
        view.update(cx, |view, cx| {
            view.apply_style(style, cx);
        });
        self.panes.insert(
            pane_id.clone(),
            PaneRuntime {
                session: handle,
                view,
                subscription: Some(subscription),
                title,
                kind,
                cwd,
                program,
                args,
                ssh_control: None,
                ssh_ip: None,
                remote_fs: None,
                remote_root: None,
                visible: false,
            },
        );
        pane_id
    }

    pub(super) fn split_pane(
        &mut self,
        tab_id: String,
        pane_id: String,
        direction: SplitDirection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.panes.get(&pane_id) else {
            return;
        };
        if self.is_remote() {
            self.split_remote_pane(tab_id, pane_id, direction, cx);
            return;
        }
        if pane.kind != SessionKind::Local {
            self.error = Some(
                self.tr(
                    "SSH split needs a saved connection profile (next milestone).",
                    "SSH 分屏需要已保存的连接配置（后续版本）。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        // A split starts where this pane's shell is now, including a manual
        // `cd`; the spawn directory is only the fallback when the OS cannot
        // report the live cwd (macOS local panes).
        let cwd = pane
            .session
            .current_dir()
            .or_else(|| pane.cwd.clone())
            .or_else(|| self.shell_cwd(None));
        let mut config = self.local_session_config(cwd);
        config.palette = self.theme.terminal();
        let program = config.program.clone();
        let args = config.args.clone();
        let spawn_cwd = config.cwd.clone();
        // A ConPTY spawn takes long enough to hitch the UI when it runs on the
        // frame thread. Start it in the background and insert the split when
        // the shell exists; the pane appears a few milliseconds later but the
        // window keeps painting and accepting input.
        let split_started = Instant::now();
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = spawn_local(config);
            log::info!("local split: pty ready in {:?}", split_started.elapsed());
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(handle) => {
                        let new_pane_id =
                            this.install_local_pane(cx, Arc::new(handle), spawn_cwd, program, args);
                        let split_id = this.fresh_layout_id('s');
                        if this.layout.split_pane(
                            &tab_id,
                            &pane_id,
                            direction,
                            split_id,
                            new_pane_id.clone(),
                            0.5,
                        ) {
                            this.layout.set_active_pane(&tab_id, &new_pane_id);
                            this.focus_pending = Some(new_pane_id);
                            this.error = None;
                        } else if let Some(pane) = this.panes.remove(&new_pane_id) {
                            // The tab or source pane closed while the shell
                            // was starting; do not leak a hidden session.
                            pane.session.kill();
                        }
                    }
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                log::info!("local split: ready in {:?}", split_started.elapsed());
                this.persist_layouts(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn close_pane(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        let title = self
            .layout
            .pane_tab(pane_id)
            .map(|tab| tab.title.clone())
            .or_else(|| self.panes.get(pane_id).map(|pane| pane.title.clone()))
            .unwrap_or_else(|| self.tr("pane", "窗格").to_string());
        let target = TerminalCloseTarget::Pane(pane_id.to_string());
        if self.request_terminal_close(target, title, &[pane_id.to_string()], cx) {
            return;
        }
        self.perform_close_pane(pane_id, cx);
    }

    fn perform_close_pane(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        self.pending_panes.remove(pane_id);
        // A pane still connects: abort the handshake now instead of letting a
        // loaded server hold it in "connecting…" until the timeout.
        self.cancel_pending_connection(pane_id);
        let Some(tab) = self.layout.pane_tab(pane_id).cloned() else {
            // A pane that never made it into the layout still owns a session.
            if let Some(pane) = self.panes.remove(pane_id) {
                pane.session.kill();
            }
            return;
        };
        if let Some(pane) = self.panes.remove(pane_id) {
            pane.session.kill();
        }
        self.layout.remove_pane(&tab.id, pane_id);
        if self.layout.tab(&tab.id).is_some_and(|tab| tab.is_empty()) {
            self.layout.remove_tab(&tab.id);
        }
        self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        self.persist_layouts(cx);
        cx.notify();
    }

    pub(super) fn close_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        let leaves: Vec<String> = self
            .layout
            .tab(tab_id)
            .map(|tab| tab.leaves().into_iter().map(str::to_string).collect())
            .unwrap_or_default();
        let title = self
            .layout
            .tab(tab_id)
            .map(|tab| tab.title.clone())
            .unwrap_or_else(|| self.tr("tab", "标签页").to_string());
        let target = TerminalCloseTarget::Tab(tab_id.to_string());
        if self.request_terminal_close(target, title, &leaves, cx) {
            return;
        }
        self.perform_close_tab(tab_id, cx);
    }

    pub(super) fn close_tab_scope(
        &mut self,
        tab_id: &str,
        scope: TabCloseScope,
        cx: &mut Context<Self>,
    ) {
        let Some(target_index) = self.layout.tabs.iter().position(|tab| tab.id == tab_id) else {
            return;
        };
        if scope == TabCloseScope::This {
            self.close_tab(tab_id, cx);
            return;
        }

        let tab_ids: Vec<String> =
            terminal_close_indexes(self.layout.tabs.len(), target_index, scope)
                .into_iter()
                .filter_map(|index| self.layout.tabs.get(index).map(|tab| tab.id.clone()))
                .collect();
        let activate_after = (scope != TabCloseScope::All).then(|| tab_id.to_string());
        self.close_tabs(&tab_ids, activate_after.as_deref(), cx);
    }

    fn close_tabs(
        &mut self,
        tab_ids: &[String],
        activate_after: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let mut seen = HashSet::new();
        let tab_ids: Vec<String> = tab_ids
            .iter()
            .filter(|tab_id| self.layout.tab(tab_id).is_some())
            .filter(|tab_id| seen.insert((*tab_id).clone()))
            .cloned()
            .collect();
        if tab_ids.is_empty() {
            return;
        }

        let leaves: Vec<String> = tab_ids
            .iter()
            .filter_map(|tab_id| self.layout.tab(tab_id))
            .flat_map(|tab| tab.leaves().into_iter().map(str::to_string))
            .collect();
        let target = TerminalCloseTarget::Tabs {
            tab_ids: tab_ids.clone(),
            activate_after: activate_after.map(str::to_string),
        };
        let title = if tab_ids.len() == 1 {
            self.layout
                .tab(&tab_ids[0])
                .map(|tab| tab.title.clone())
                .unwrap_or_default()
        } else {
            self.tr("selected tabs", "选中的标签").to_string()
        };
        if self.request_terminal_close(target, title, &leaves, cx) {
            return;
        }
        self.perform_close_tabs(&tab_ids, activate_after, cx);
    }

    fn perform_close_tab(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        self.perform_close_tabs(&[tab_id.to_string()], None, cx);
    }

    fn perform_close_tabs(
        &mut self,
        tab_ids: &[String],
        activate_after: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let leaves: Vec<String> = tab_ids
            .iter()
            .filter_map(|tab_id| self.layout.tab(tab_id))
            .flat_map(|tab| tab.leaves().into_iter().map(str::to_string))
            .collect();
        for pane_id in leaves {
            self.pending_panes.remove(&pane_id);
            self.cancel_pending_connection(&pane_id);
            if let Some(pane) = self.panes.remove(&pane_id) {
                pane.session.kill();
            }
        }
        for tab_id in tab_ids {
            self.layout.remove_tab(tab_id);
        }
        if let Some(tab_id) = activate_after {
            self.layout.activate_tab(tab_id);
        }
        self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Route every tab/pane close through the same live-work guard.
    ///
    /// Returns `true` when confirmation is pending, so the caller must not
    /// remove any layout nodes or sessions yet.
    fn request_terminal_close(
        &mut self,
        target: TerminalCloseTarget,
        title: String,
        pane_ids: &[String],
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((running_panes, running_processes, agent_names)) =
            self.running_terminal_work(pane_ids)
        else {
            return false;
        };
        self.pending_terminal_close = Some(PendingTerminalClose {
            target,
            title,
            running_panes,
            running_processes,
            agent_names,
        });
        cx.notify();
        true
    }

    /// Summarise panes whose close would terminate live work.
    ///
    /// A local process snapshot is refreshed on the click so a script started
    /// between status polls is still caught. Agent status is the fallback when
    /// the process table (or a remote probe) is unavailable.
    fn running_terminal_work(&self, pane_ids: &[String]) -> Option<(usize, usize, Vec<String>)> {
        let mut running_panes = 0usize;
        let mut running_processes = 0usize;
        let mut agent_names = Vec::new();
        for pane_id in pane_ids {
            let Some(pane) = self.panes.get(pane_id) else {
                continue;
            };
            let meta = pane.session.meta();
            let activity = pane.session.refresh_process_activity();
            let agent_working = meta.agent.is_some()
                && matches!(
                    meta.status,
                    SessionStatus::Working
                        | SessionStatus::Thinking
                        | SessionStatus::Waiting
                        | SessionStatus::Blocked
                );
            // A shell-local loop can emit output without spawning a child.
            // Recent output is therefore live work too; the short window
            // avoids treating the output of a finished one-shot command as a
            // permanently running program.
            let streaming = meta
                .last_output_ms
                .is_some_and(|last| meta.elapsed_ms().saturating_sub(last) < 1_000);
            if !activity.is_running() && !agent_working && !streaming {
                continue;
            }
            running_panes += 1;
            running_processes += activity
                .running_processes
                .max(usize::from(agent_working || streaming));
            if let Some(agent) = &meta.agent
                && !agent_names.iter().any(|name| name == &agent.name)
            {
                agent_names.push(agent.name.clone());
            }
        }
        (running_panes > 0).then_some((running_panes, running_processes, agent_names))
    }

    pub(super) fn confirm_terminal_close(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_terminal_close.take() else {
            return;
        };
        match pending.target {
            TerminalCloseTarget::Tab(tab_id) => self.perform_close_tab(&tab_id, cx),
            TerminalCloseTarget::Tabs {
                tab_ids,
                activate_after,
            } => self.perform_close_tabs(&tab_ids, activate_after.as_deref(), cx),
            TerminalCloseTarget::Pane(pane_id) => self.perform_close_pane(&pane_id, cx),
        }
    }

    pub(super) fn terminal_close_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pending) = self.pending_terminal_close.as_ref() else {
            return div().into_any_element();
        };
        let title = match (&pending.target, self.settings.language) {
            (TerminalCloseTarget::Tab(_), Language::En) => {
                format!("Close tab \"{}\"", pending.title)
            }
            (TerminalCloseTarget::Tab(_), Language::Zh) => {
                format!("关闭标签页“{}”", pending.title)
            }
            (TerminalCloseTarget::Tabs { tab_ids, .. }, Language::En) => format!(
                "Close {} tab{}",
                tab_ids.len(),
                if tab_ids.len() == 1 { "" } else { "s" }
            ),
            (TerminalCloseTarget::Tabs { tab_ids, .. }, Language::Zh) => {
                format!("关闭 {} 个标签页", tab_ids.len())
            }
            (TerminalCloseTarget::Pane(_), Language::En) => {
                format!("Close this pane in \"{}\"", pending.title)
            }
            (TerminalCloseTarget::Pane(_), Language::Zh) => {
                format!("关闭“{}”中的这个窗格", pending.title)
            }
        };
        let warning = match self.settings.language {
            Language::En => format!(
                "{} pane{} still running {} process{}. Closing will terminate the agent, script, build or test in those panes.",
                pending.running_panes,
                if pending.running_panes == 1 { "" } else { "s" },
                pending.running_processes,
                if pending.running_processes == 1 {
                    ""
                } else {
                    "es"
                },
            ),
            Language::Zh => format!(
                "{} 个窗格仍在运行 {} 个程序。关闭会终止其中正在运行的 Agent、脚本、构建或测试。",
                pending.running_panes, pending.running_processes,
            ),
        };
        let agents = (!pending.agent_names.is_empty()).then(|| {
            format!(
                "{}{}",
                self.tr("Running agent: ", "运行中的 Agent："),
                pending.agent_names.join(", ")
            )
        });
        let mut content = vec![
            div()
                .text_lg()
                .font_weight(gpui::FontWeight::BOLD)
                .child(title)
                .into_any_element(),
            div()
                .text_xs()
                .text_color(rgba(self.theme.muted))
                .child(warning)
                .into_any_element(),
        ];
        if let Some(agents) = agents {
            content.push(
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.accent))
                    .child(agents)
                    .into_any_element(),
            );
        }
        self.confirm_dialog(
            cx,
            500.0,
            content,
            "terminal-close-cancel",
            self.tr("Keep running", "保持运行"),
            |this, _event, _window, cx| {
                this.pending_terminal_close = None;
                cx.notify();
            },
            "terminal-close-confirm",
            self.tr("Close and terminate", "关闭并终止"),
            true,
            |this, _event, _window, cx| this.confirm_terminal_close(cx),
        )
    }

    pub(super) fn activate_tab(
        &mut self,
        tab_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Re-clicking the active tab only moves focus; the workspace panels
        // already show this tab's pane. Neither the Git refresh nor the
        // layout write is free, so neither may run for a no-op switch. Compare
        // before `activate_tab` writes the new id.
        let switch_started = std::time::Instant::now();
        let unchanged = self.layout.active_tab.as_deref() == Some(tab_id);
        if self.layout.activate_tab(tab_id) {
            if let Some(pane_id) = self
                .layout
                .tab(tab_id)
                .and_then(|tab| tab.active_pane.clone())
            {
                self.focus_pending = Some(pane_id);
            }
            self.focus_active(window, cx);
            if unchanged {
                return;
            }
            self.sync_git_async(cx);
            self.sync_tree(cx);
            if self.is_remote() {
                self.ensure_remote_workspace(cx);
                self.scan_remote_agents(cx);
            } else if self.workspace_remote_git().is_some() {
                self.scan_remote_agents(cx);
            }
            self.persist_layouts(cx);
            log::debug!(
                "tab switch: {:.2} ms",
                switch_started.elapsed().as_secs_f64() * 1000.0
            );
            cx.notify();
        }
    }

    /// Whether `pane_id` already is the active pane of `tab_id`.
    fn pane_is_active(&self, tab_id: &str, pane_id: &str) -> bool {
        self.layout.active_tab.as_deref() == Some(tab_id)
            && self
                .layout
                .tab(tab_id)
                .and_then(|tab| tab.active_pane.as_deref())
                == Some(pane_id)
    }

    /// The pane's tab when a click inside that pane may activate it.
    ///
    /// Only the active tab is painted, so a click can never legitimately
    /// target a pane of another tab; a stale event must not move that tab's
    /// active pane and refresh the panels for the wrong shell.
    fn clicked_pane_tab(layout: &Layout, pane_id: &str) -> Option<String> {
        let tab = layout.pane_tab(pane_id)?;
        (layout.active_tab.as_deref() == Some(tab.id.as_str())).then(|| tab.id.clone())
    }

    /// Adopt `pane_id` as the tab's active pane and, on a real switch, refresh
    /// everything whose content follows the active pane.
    ///
    /// `focus` is the window for callers whose surface did not already focus
    /// the terminal view (the pane header, keyboard pane cycling). A click
    /// inside the terminal area passes `None` because the view focused itself
    /// before the `Activated` event reached the shell.
    ///
    /// Focus is cheap, the workspace refresh below is not: the Git refresh
    /// alone used to run several blocking `git` subprocesses (hundreds of
    /// milliseconds on Windows), and the layout write does an fsync.
    /// Clicking the pane that is already active - its header buttons
    /// included - must not pay for either again; only a real pane/tab switch
    /// changes what the FILES/SEARCH/GIT panels show.
    fn adopt_active_pane(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        focus: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        let switch_started = std::time::Instant::now();
        let unchanged = self.pane_is_active(tab_id, pane_id);
        if !self.layout.set_active_pane(tab_id, pane_id) {
            return false;
        }
        if let Some(window) = focus
            && let Some(pane) = self.panes.get(pane_id)
        {
            let focus = pane.view.read(cx).focus_handle().clone();
            window.focus(&focus, cx);
        }
        if unchanged {
            return true;
        }
        self.refresh_active_pane_targets(cx);
        log::debug!(
            "pane switch: {:.2} ms",
            switch_started.elapsed().as_secs_f64() * 1000.0
        );
        true
    }

    /// Panels whose content is scoped to the active pane.
    ///
    /// Only a real pane switch calls this; see [`Self::adopt_active_pane`].
    fn refresh_active_pane_targets(&mut self, cx: &mut Context<Self>) {
        self.sync_git_async(cx);
        self.sync_tree(cx);
        if self.is_remote() {
            self.ensure_remote_workspace(cx);
            self.scan_remote_agents(cx);
        } else if self.workspace_remote_git().is_some() {
            self.scan_remote_agents(cx);
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    pub(super) fn activate_pane(
        &mut self,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.adopt_active_pane(tab_id, pane_id, Some(window), cx);
    }

    /// A mouse press inside the terminal area activates that pane.
    ///
    /// The view took keyboard focus before emitting
    /// `TerminalViewEvent::Activated`; mirroring the click into the layout is
    /// what used to require clicking the pane header. Without it, typing went
    /// to the clicked shell while the FILES/SEARCH/GIT panels and every
    /// shortcut that targets the active pane still named the previous one.
    pub(super) fn activate_pane_from_view(&mut self, pane_id: &str, cx: &mut Context<Self>) {
        let Some(tab_id) = Self::clicked_pane_tab(&self.layout, pane_id) else {
            return;
        };
        self.adopt_active_pane(&tab_id, pane_id, None, cx);
    }

    pub(super) fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, pane_id)) = self.active_ids() {
            if let Some(pane) = self.panes.get(&pane_id) {
                let focus = pane.view.read(cx).focus_handle().clone();
                window.focus(&focus, cx);
            }
            self.focus_pending = None;
        }
    }

    /// Toggle zoom for one pane: it fills the tab's whole pane area until the
    /// zoom is toggled again. Only the view changes; the session keeps running
    /// and the split tree (including the other panes) stays intact. A tab with
    /// a single pane is already full-area, so zoom does nothing there.
    pub(super) fn toggle_pane_zoom(&mut self, tab_id: &str, pane_id: &str, cx: &mut Context<Self>) {
        if self
            .layout
            .tab(tab_id)
            .is_none_or(|tab| !tab.contains(pane_id) || !tab.can_zoom())
        {
            return;
        }
        self.layout.toggle_zoom(tab_id, pane_id);
        if self
            .layout
            .tab(tab_id)
            .is_some_and(|tab| tab.zoomed_pane() == Some(pane_id))
        {
            self.layout.set_active_pane(tab_id, pane_id);
            self.focus_pending = Some(pane_id.to_string());
        }
        self.persist_layouts(cx);
        cx.notify();
    }

    /// Record which pane a dragged pane header is currently over.
    ///
    /// Every pane's drag-move listener fires for every mouse move and reports
    /// its own bounds, so each pane derives the answer absolutely instead of
    /// toggling on enter/leave; leaving the pane area clears the target.
    pub(super) fn set_pane_drag_target(&mut self, target: Option<String>, cx: &mut Context<Self>) {
        if self.pane_drag_target != target {
            self.pane_drag_target = target;
            cx.notify();
        }
    }

    pub(super) fn set_tab_drag_target(
        &mut self,
        target: Option<TabDropTarget>,
        cx: &mut Context<Self>,
    ) {
        if self.tab_drag_target != target {
            self.tab_drag_target = target;
            cx.notify();
        }
    }

    pub(super) fn clear_tab_drag_target_for(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        if self
            .tab_drag_target
            .as_ref()
            .is_some_and(|target| target.tab_id == tab_id)
        {
            self.set_tab_drag_target(None, cx);
        }
    }

    /// Apply the insertion preview recorded by the target tab. The tab order
    /// is the only state that changes: panes, sessions and the active tab id
    /// stay attached to their tabs.
    pub(super) fn drop_tab_drag(
        &mut self,
        drag: &TabDrag,
        target_tab_id: &str,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .tab_drag_target
            .take()
            .filter(|target| target.tab_id == target_tab_id)
            .or_else(|| {
                let source = self
                    .layout
                    .tabs
                    .iter()
                    .position(|tab| tab.id == drag.tab_id)?;
                let target = self
                    .layout
                    .tabs
                    .iter()
                    .position(|tab| tab.id == target_tab_id)?;
                Some(TabDropTarget {
                    tab_id: target_tab_id.to_string(),
                    after_target: drag_prefers_after(Some(source), Some(target)),
                })
            });
        let Some(target) = target else {
            return;
        };
        if target.tab_id == target_tab_id
            && target.tab_id != drag.tab_id
            && self
                .layout
                .move_tab(&drag.tab_id, &target.tab_id, target.after_target)
        {
            self.persist_layouts(cx);
        }
        cx.notify();
    }

    /// Whether a dragged pane header is currently over `this_pane`, which is
    /// what makes that pane the swap target. Only panes of the same tab
    /// qualify, and a pane is never its own target.
    pub(super) fn pane_is_drag_target(
        pointer: Point<Pixels>,
        pane_bounds: Bounds<Pixels>,
        drag_tab: &str,
        drag_pane: &str,
        this_tab: &str,
        this_pane: &str,
    ) -> bool {
        drag_tab == this_tab && drag_pane != this_pane && pane_bounds.contains(&pointer)
    }

    /// Whether dropping `drag` on `target_pane` may swap the two panes: same
    /// tab, two different panes. Cross-tab moves are a separate feature.
    pub(super) fn pane_swap_allowed(
        drag_tab: &str,
        drag_pane: &str,
        target_tab: &str,
        target_pane: &str,
    ) -> bool {
        drag_tab == target_tab && drag_pane != target_pane
    }

    /// Swap the dragged pane with the pane it was dropped on.
    ///
    /// Both panes must belong to the same tab; a drop on the dragged pane
    /// itself or on another tab is ignored. The swap only rewrites which leaf
    /// holds which pane in the split tree - sizes and sessions are untouched -
    /// and focus follows the dragged pane, which is where the user left it.
    pub(super) fn drop_pane_drag(
        &mut self,
        drag: &PaneDrag,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pane_drag_target = None;
        let same_tab = self.layout.pane_tab(target).is_some_and(|tab| {
            Self::pane_swap_allowed(&drag.tab_id, &drag.pane_id, &tab.id, target)
                && tab.contains(&drag.pane_id)
        });
        if !same_tab || !self.layout.swap_panes(&drag.tab_id, &drag.pane_id, target) {
            cx.notify();
            return;
        }
        self.layout.set_active_pane(&drag.tab_id, &drag.pane_id);
        if let Some(pane) = self.panes.get(&drag.pane_id) {
            let focus = pane.view.read(cx).focus_handle().clone();
            window.focus(&focus, cx);
        }
        log::debug!("pane swap: {} <-> {}", drag.pane_id, target);
        self.persist_layouts(cx);
        cx.notify();
    }

    pub(super) fn split_active(
        &mut self,
        direction: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((tab_id, pane_id)) = self.active_ids() {
            self.split_pane(tab_id, pane_id, direction, window, cx);
        }
    }

    pub(super) fn next_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.layout.tabs.is_empty() {
            return;
        }
        let current = self
            .layout
            .tabs
            .iter()
            .position(|tab| Some(tab.id.as_str()) == self.layout.active_tab.as_deref())
            .unwrap_or(0);
        let len = self.layout.tabs.len();
        let next = if forward {
            (current + 1) % len
        } else {
            (current + len - 1) % len
        };
        let tab_id = self.layout.tabs[next].id.clone();
        self.activate_tab(&tab_id, window, cx);
    }

    pub(super) fn focus_next_pane(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.layout.active() else {
            return;
        };
        let leaves: Vec<String> = tab.leaves().into_iter().map(str::to_string).collect();
        if leaves.is_empty() {
            return;
        }
        let current = tab
            .active_pane
            .as_ref()
            .and_then(|active| leaves.iter().position(|pane| pane == active))
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % leaves.len()
        } else {
            (current + leaves.len() - 1) % leaves.len()
        };
        let tab_id = tab.id.clone();
        let pane_id = leaves[next].clone();
        self.activate_pane(&tab_id, &pane_id, window, cx);
    }
}

/// Prefer the active pane's backend, then any pane of the active workspace.
///
/// Every pane of a remote workspace shares one `RemoteFs`, so the fallback
/// yields the same backend. It matters because the active pane can be a split
/// that is still connecting and therefore has no backend yet; panels are
/// workspace-scoped and must keep painting instead of resetting.
fn pick_workspace_remote<'a, T>(
    active: Option<&'a T>,
    mut all: impl Iterator<Item = &'a T>,
) -> Option<&'a T> {
    active.or_else(|| all.next())
}

fn terminal_close_indexes(
    tab_count: usize,
    target_index: usize,
    scope: TabCloseScope,
) -> Vec<usize> {
    if target_index >= tab_count {
        return Vec::new();
    }
    match scope {
        TabCloseScope::This => vec![target_index],
        TabCloseScope::Others => (0..tab_count)
            .filter(|index| *index != target_index)
            .collect(),
        TabCloseScope::Right => (target_index + 1..tab_count).collect(),
        TabCloseScope::Left => (0..target_index).collect(),
        TabCloseScope::All => (0..tab_count).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A split reserves its pane in the layout before the SSH shell connects,
    /// so the active pane can have no backend while a sibling still owns the
    /// workspace's `RemoteFs`. The panels must keep that backend.
    #[test]
    fn the_workspace_backend_falls_back_to_any_pane() {
        let active = 1;
        let sibling = 2;
        assert_eq!(
            pick_workspace_remote(Some(&active), [&sibling].into_iter()),
            Some(&active)
        );
        assert_eq!(
            pick_workspace_remote(None, [&sibling].into_iter()),
            Some(&sibling)
        );
        let empty: [&i32; 0] = [];
        assert_eq!(pick_workspace_remote::<i32>(None, empty.into_iter()), None);
    }

    #[test]
    fn tab_close_scopes_are_relative_to_the_clicked_tab() {
        assert_eq!(terminal_close_indexes(4, 1, TabCloseScope::This), vec![1]);
        assert_eq!(
            terminal_close_indexes(4, 1, TabCloseScope::Others),
            vec![0, 2, 3]
        );
        assert_eq!(
            terminal_close_indexes(4, 1, TabCloseScope::Right),
            vec![2, 3]
        );
        assert_eq!(terminal_close_indexes(4, 1, TabCloseScope::Left), vec![0]);
        assert_eq!(
            terminal_close_indexes(4, 1, TabCloseScope::All),
            vec![0, 1, 2, 3]
        );
        assert!(terminal_close_indexes(4, 4, TabCloseScope::All).is_empty());
    }

    /// A table row: the flag to set, and the surface that must then own keys.
    type SurfaceCase = (fn(&mut ModalSurfaces), KeyboardOwner);

    /// One flag setter per surface: if a variant is ever added without a live
    /// flag, or a flag without a variant, this table stops compiling.
    fn surfaces() -> Vec<SurfaceCase> {
        use KeyboardOwner::*;
        vec![
            (|s| s.startup_remote = true, StartupRemote),
            (|s| s.app_close = true, AppCloseConfirm),
            (|s| s.terminal_close = true, TerminalCloseConfirm),
            (|s| s.palette = true, Palette),
            (|s| s.settings_reset = true, SettingsResetConfirm),
            (|s| s.shortcut_recording = true, ShortcutRecording),
            (|s| s.agent_explain = true, AgentExplain),
            (|s| s.discard = true, DiscardConfirm),
            (|s| s.move_conflict = true, MoveConflictConfirm),
            (|s| s.workspace_close = true, WorkspaceCloseConfirm),
            (|s| s.new_tab_input = true, NewTabInput),
            (|s| s.ssh_delete = true, SshDeleteConfirm),
            (|s| s.ssh_picker = true, SshPicker),
            (|s| s.ssh_form = true, SshForm),
            (|s| s.workspace_input = true, WorkspaceInput),
            (|s| s.inline_file_edit = true, InlineFileEdit),
            (|s| s.file_dialog = true, FileDialog),
            (|s| s.context_menu = true, ContextMenu),
            (|s| s.custom_agent_form = true, CustomAgentForm),
            (|s| s.rename = true, Rename),
            (|s| s.settings_dropdown = true, SettingsDropdown),
            (|s| s.settings = true, Settings),
            (|s| s.branch_input = true, BranchInput),
        ]
    }

    #[test]
    fn every_surface_owns_the_keyboard_on_its_own() {
        assert_eq!(ModalSurfaces::default().owner(), KeyboardOwner::Layout);
        let mut seen = Vec::new();
        for (set, expected) in surfaces() {
            let mut state = ModalSurfaces::default();
            set(&mut state);
            assert_eq!(state.owner(), expected);
            assert!(state.owner().is_modal());
            seen.push(expected);
        }
        let mut unique = seen.clone();
        unique.sort_by_key(|owner| format!("{owner:?}"));
        unique.dedup();
        assert_eq!(
            unique.len(),
            23,
            "every modal variant needs exactly one flag and one case"
        );
    }

    #[test]
    fn two_open_surfaces_resolve_in_the_key_handler_order() {
        use KeyboardOwner::*;
        // Pairs a user can actually reach at the same time (or that share a
        // frame): the first one listed here is the one that owns Escape and
        // Enter, and therefore the one the key handler's branch handles.
        let pairs: Vec<SurfaceCase> = vec![
            (
                |s| {
                    s.startup_remote = true;
                    s.palette = true;
                },
                StartupRemote,
            ),
            (
                |s| {
                    s.app_close = true;
                    s.palette = true;
                },
                AppCloseConfirm,
            ),
            (
                |s| {
                    s.terminal_close = true;
                    s.palette = true;
                },
                TerminalCloseConfirm,
            ),
            (
                |s| {
                    s.palette = true;
                    s.rename = true;
                },
                Palette,
            ),
            (
                |s| {
                    s.palette = true;
                    s.context_menu = true;
                },
                Palette,
            ),
            (
                |s| {
                    s.palette = true;
                    s.settings = true;
                },
                Palette,
            ),
            (
                |s| {
                    s.palette = true;
                    s.agent_explain = true;
                },
                Palette,
            ),
            (
                |s| {
                    s.palette = true;
                    s.shortcut_recording = true;
                },
                Palette,
            ),
            (
                |s| {
                    s.settings_reset = true;
                    s.shortcut_recording = true;
                },
                SettingsResetConfirm,
            ),
            (
                |s| {
                    s.agent_explain = true;
                    s.settings = true;
                },
                AgentExplain,
            ),
            (
                |s| {
                    s.discard = true;
                    s.workspace_close = true;
                },
                DiscardConfirm,
            ),
            (
                |s| {
                    s.workspace_close = true;
                    s.file_dialog = true;
                },
                WorkspaceCloseConfirm,
            ),
            (
                |s| {
                    s.new_tab_input = true;
                    s.file_dialog = true;
                },
                NewTabInput,
            ),
            (
                |s| {
                    s.ssh_picker = true;
                    s.workspace_input = true;
                },
                SshPicker,
            ),
            (
                |s| {
                    s.ssh_form = true;
                    s.workspace_input = true;
                },
                SshForm,
            ),
            (
                |s| {
                    s.workspace_input = true;
                    s.inline_file_edit = true;
                },
                WorkspaceInput,
            ),
            (
                |s| {
                    s.inline_file_edit = true;
                    s.file_dialog = true;
                },
                InlineFileEdit,
            ),
            (
                |s| {
                    s.context_menu = true;
                    s.rename = true;
                },
                ContextMenu,
            ),
            (
                |s| {
                    s.custom_agent_form = true;
                    s.settings = true;
                },
                CustomAgentForm,
            ),
            (
                |s| {
                    s.settings_dropdown = true;
                    s.settings = true;
                },
                SettingsDropdown,
            ),
        ];
        for (set, expected) in pairs {
            let mut state = ModalSurfaces::default();
            set(&mut state);
            assert_eq!(state.owner(), expected);
        }
    }

    #[test]
    fn a_layout_with_nothing_open_owns_no_modal_keys() {
        assert_eq!(ModalSurfaces::default().owner(), KeyboardOwner::Layout);
        assert!(!ModalSurfaces::default().owner().is_modal());
    }

    #[test]
    fn a_terminal_click_activates_only_a_pane_of_the_active_tab() {
        let mut layout = Layout::default();
        layout.add_tab(TabLayout::new("t1", "1", "p1"));
        layout.add_tab(TabLayout::new("t2", "2", "p2"));
        assert!(layout.activate_tab("t1"));
        // The painted pane of the active tab is the one a click can reach.
        let clicked = CobDeckApp::clicked_pane_tab(&layout, "p1");
        assert_eq!(clicked.as_deref(), Some("t1"));
        // A stale click must never move the active pane of a background tab.
        assert_eq!(CobDeckApp::clicked_pane_tab(&layout, "p2"), None);
        assert_eq!(CobDeckApp::clicked_pane_tab(&layout, "missing"), None);
    }

    #[test]
    fn a_pane_drag_targets_only_another_pane_of_the_same_tab() {
        let bounds = Bounds::new(
            gpui::point(px(100.0), px(50.0)),
            gpui::size(px(200.0), px(100.0)),
        );
        let inside = gpui::point(px(150.0), px(75.0));
        let outside = gpui::point(px(400.0), px(75.0));
        assert!(CobDeckApp::pane_is_drag_target(
            inside, bounds, "t1", "p1", "t1", "p2"
        ));
        // Same pane, another tab, or outside the pane's bounds are not targets.
        assert!(!CobDeckApp::pane_is_drag_target(
            inside, bounds, "t1", "p1", "t1", "p1"
        ));
        assert!(!CobDeckApp::pane_is_drag_target(
            inside, bounds, "t1", "p1", "t2", "p2"
        ));
        assert!(!CobDeckApp::pane_is_drag_target(
            outside, bounds, "t1", "p1", "t1", "p2"
        ));
    }

    #[test]
    fn a_pane_drop_swaps_two_distinct_panes_of_one_tab() {
        assert!(CobDeckApp::pane_swap_allowed("t1", "p1", "t1", "p2"));
        assert!(!CobDeckApp::pane_swap_allowed("t1", "p1", "t1", "p1"));
        assert!(!CobDeckApp::pane_swap_allowed("t1", "p1", "t2", "p2"));
    }
}
