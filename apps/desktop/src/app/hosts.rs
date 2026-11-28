//! Multi-host remote windows.
//!
//! A window used to be bound to exactly one SSH host: `remote` was the
//! connection and `workspaces`/`spaces`/`layouts` belonged to it implicitly.
//! Multi-host keeps that shape for the *active* host (so every existing code
//! path still reads the same fields) and adds a registry of the other hosts.
//! Switching hosts takes the whole per-host state out and installs the next
//! one, exactly like `SpaceRuntime` swaps workspaces.
//!
//! The invariant every operation here maintains:
//!
//! * `active_host` is `Some` for the window's lifetime in a remote window,
//!   even while its connection is down (`remote == None`);
//! * the active host is never in `hosts`, and `host_order` lists every host,
//!   active included;
//! * the active workspace's live runtime is either in the flat fields (active
//!   host) or in that host's `spaces` (every other host).
//!
//! Child module of `app`. Methods take `CobDeckApp`; they share the state
//! defined in the parent module.

use super::workspaces::{merge_layout_changes, write_backup_file};
use super::*;

impl HostState {
    /// Load a host that is not connected yet: its workspaces, layouts, editor
    /// state and shell history come from that host's own state subtree. The
    /// connection stays `None` until the user connects it.
    pub(super) fn load(global_state_path: &Path, identity: &HostIdentity) -> Self {
        let state_path = storage::remote_state_path(
            global_state_path,
            &identity.user,
            &identity.host,
            identity.port,
        );
        let workspaces = WorkspaceSet::load_remote(&state_path).unwrap_or_default();
        let stored_layouts = load_layout_store(&state_path);
        let workspace_state_path = storage::workspace_state(&state_path);
        let workspace_states = load_workspace_states(&workspace_state_path);
        let command_history = CommandHistoryStore::load(storage::history_file(
            global_state_path,
            &identity.user,
            &identity.host,
            identity.port,
        ));
        Self {
            remote: None,
            state_path,
            workspaces_baseline: workspaces.clone(),
            workspaces,
            layouts_flushed: stored_layouts.clone(),
            stored_layouts,
            spaces: HashMap::new(),
            workspace_states_saved: workspace_states.clone(),
            workspace_states,
            workspace_state_path,
            command_history,
            remote_history_imported: false,
            remote_agents: Vec::new(),
            remote_agents_root: None,
            remote_agents_signature: 0,
        }
    }

    /// Move the active host's state out of the shell. The active workspace's
    /// live runtime is stashed into `spaces` first so nothing is lost when the
    /// host leaves the screen.
    pub(super) fn take_active(app: &mut CobDeckApp) -> Self {
        if let Some(id) = app.workspaces.active_id().map(str::to_string) {
            let space = SpaceRuntime::take_active(app);
            app.spaces.insert(id, space);
        } else {
            app.layout = Layout::new();
            app.panes.clear();
            app.editors.clear();
            app.active_editor = 0;
            app.nav = NavigationHistory::default();
        }
        Self {
            remote: app.remote.take(),
            state_path: std::mem::take(&mut app.state_path),
            workspaces: std::mem::take(&mut app.workspaces),
            workspaces_baseline: std::mem::take(&mut app.workspaces_baseline),
            stored_layouts: std::mem::take(&mut app.stored_layouts),
            layouts_flushed: std::mem::take(&mut app.layouts_flushed),
            spaces: std::mem::take(&mut app.spaces),
            workspace_states: std::mem::take(&mut app.workspace_states),
            workspace_states_saved: std::mem::take(&mut app.workspace_states_saved),
            workspace_state_path: std::mem::take(&mut app.workspace_state_path),
            // The history store is shared through its `Arc`: the panes keep
            // recording into it while the host is backgrounded.
            command_history: Arc::clone(&app.command_history),
            remote_history_imported: std::mem::take(&mut app.remote_history_imported),
            remote_agents: std::mem::take(&mut app.remote_agents),
            remote_agents_root: std::mem::take(&mut app.remote_agents_root),
            remote_agents_signature: std::mem::take(&mut app.remote_agents_signature),
        }
    }

    /// Put this host's state back into the flat fields. The caller installs
    /// the active workspace with [`CobDeckApp::install_active_space`].
    pub(super) fn install(self, app: &mut CobDeckApp) {
        app.remote = self.remote;
        app.state_path = self.state_path;
        app.workspaces = self.workspaces;
        app.workspaces_baseline = self.workspaces_baseline;
        app.stored_layouts = self.stored_layouts;
        app.layouts_flushed = self.layouts_flushed;
        app.spaces = self.spaces;
        app.workspace_states = self.workspace_states;
        app.workspace_states_saved = self.workspace_states_saved;
        app.workspace_state_path = self.workspace_state_path;
        app.command_history = self.command_history;
        app.remote_history_imported = self.remote_history_imported;
        app.remote_agents = self.remote_agents;
        app.remote_agents_root = self.remote_agents_root;
        app.remote_agents_signature = self.remote_agents_signature;
    }

    /// End every session of this host but keep its workspaces and layouts.
    /// The saved layouts are what the sidebar counts after a disconnect.
    fn kill_sessions(&mut self) {
        for space in self.spaces.values() {
            for pane in space.panes.values() {
                pane.session.kill();
            }
        }
        self.spaces.clear();
        self.remote = None;
    }
}

impl CobDeckApp {
    pub(super) fn active_host_id(&self) -> Option<String> {
        self.active_host.as_ref().map(HostIdentity::id)
    }

    /// Move a host row and persist the new order with the rest of the window's
    /// last-session record.
    pub(super) fn move_host_order(
        &mut self,
        host_id: &str,
        target_host_id: &str,
        after_target: bool,
    ) -> bool {
        if !move_id_order(&mut self.host_order, host_id, target_host_id, after_target) {
            return false;
        }
        self.record_last_session();
        true
    }

    /// Move a workspace within one host. Workspaces are deliberately kept
    /// under their host; a drop on another host's rows is rejected.
    pub(super) fn move_workspace_on_host(
        &mut self,
        host_id: Option<&str>,
        workspace_id: &str,
        target_workspace_id: &str,
        after_target: bool,
    ) -> bool {
        let Some(host_id) = host_id else {
            if !self
                .workspaces
                .move_workspace(workspace_id, target_workspace_id, after_target)
            {
                return false;
            }
            self.persist_state();
            return true;
        };

        if self.active_host_id().as_deref() == Some(host_id) {
            if !self
                .workspaces
                .move_workspace(workspace_id, target_workspace_id, after_target)
            {
                return false;
            }
            self.persist_state();
            return true;
        }

        let Some(slot) = self.hosts.get_mut(host_id) else {
            return false;
        };
        if !slot
            .state
            .workspaces
            .move_workspace(workspace_id, target_workspace_id, after_target)
        {
            return false;
        }
        match slot
            .state
            .workspaces
            .save_merging(&slot.state.state_path, &slot.state.workspaces_baseline)
        {
            Ok(()) => slot.state.workspaces_baseline = slot.state.workspaces.clone(),
            Err(error) => {
                self.error = Some(format!(
                    "{}: {error}",
                    self.tr("cannot save workspace order", "无法保存工作区顺序")
                ));
            }
        }
        true
    }

    /// Move a session row without touching the terminal split tree. The order
    /// is stored by pane id on the active workspace and therefore survives
    /// workspace switches and app restarts.
    pub(super) fn move_sidebar_session(
        &mut self,
        workspace_id: &str,
        pane_id: &str,
        target_pane_id: &str,
        after_target: bool,
    ) -> bool {
        if self.workspaces.active_id() != Some(workspace_id) {
            return false;
        }
        let mut ids: Vec<String> = self
            .active_workspace_sessions()
            .into_iter()
            .map(|session| session.pane_id)
            .collect();
        if !move_id_order(&mut ids, pane_id, target_pane_id, after_target) {
            return false;
        }
        if !self.workspaces.set_session_order(workspace_id, ids) {
            return false;
        }
        self.persist_state();
        true
    }

    pub(super) fn identity_for(&self, host_id: &str) -> Option<HostIdentity> {
        if self.active_host_id().as_deref() == Some(host_id) {
            return self.active_host.clone();
        }
        self.hosts.get(host_id).map(|slot| slot.identity.clone())
    }

    pub(super) fn host_connection(&self, host_id: &str) -> Option<HostConnection> {
        if self.active_host_id().as_deref() == Some(host_id) {
            return Some(self.active_connection);
        }
        self.hosts.get(host_id).map(|slot| slot.connection)
    }

    /// `true` when the host already has a live control channel in this window,
    /// active or stashed.
    pub(super) fn host_is_connected(&self, host_id: &str) -> bool {
        if self.active_host_id().as_deref() == Some(host_id) {
            return self.remote.is_some();
        }
        self.hosts
            .get(host_id)
            .is_some_and(|slot| slot.connection.is_connected() && slot.state.remote.is_some())
    }

    /// Record a connection state (and the error behind a failure) for a host
    /// row. A stale id is ignored: the host may have been closed meanwhile.
    pub(super) fn set_host_connection(
        &mut self,
        host_id: &str,
        connection: HostConnection,
        error: Option<String>,
    ) {
        if self.active_host_id().as_deref() == Some(host_id) {
            self.active_connection = connection;
            self.active_connection_error = error;
            return;
        }
        if let Some(slot) = self.hosts.get_mut(host_id) {
            slot.connection = connection;
            slot.error = error;
        }
    }

    /// Register the saved hosts of a restored window. They are listed as
    /// disconnected rows; only the active host was reconnected by the
    /// launcher.
    pub(super) fn register_startup_hosts(&mut self, hosts: Vec<HostIdentity>) {
        for identity in hosts {
            let id = identity.id();
            if Some(&identity) == self.active_host.as_ref() || self.hosts.contains_key(&id) {
                continue;
            }
            let state = HostState::load(&self.global_state_path, &identity);
            if !self.host_order.contains(&id) {
                self.host_order.push(id.clone());
            }
            self.hosts.insert(
                id,
                HostSlot {
                    identity,
                    connection: HostConnection::Disconnected,
                    error: None,
                    ever_connected: false,
                    state,
                },
            );
        }
    }

    /// Move the active workspace's runtime from `spaces` into the flat fields,
    /// or leave them empty when the host has no live workspace (disconnected,
    /// never opened). Remote layouts are never replayed: every pane needs a
    /// fresh authenticated connection.
    pub(super) fn install_active_space(&mut self) {
        let active = self.workspaces.active_id().map(str::to_string);
        let space = active.and_then(|id| self.spaces.remove(&id));
        match space {
            Some(space) => space.install(self),
            None => {
                self.layout = Layout::new();
                self.panes.clear();
                self.editors.clear();
                self.active_editor = 0;
                self.nav = NavigationHistory::default();
            }
        }
    }

    /// Install a host that was handed over from another window. The entities
    /// (terminal views, sessions) move with the panes; only the root
    /// subscriptions are rebuilt.
    pub(super) fn install_handover(
        &mut self,
        mut slot: HostSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_host = Some(slot.identity.clone());
        self.active_connection = slot.connection;
        self.active_connection_error = slot.error.take();
        slot.state.install(self);
        self.install_active_space();
        self.resubscribe_handover_panes(cx);
        self.sync_pane_visibility();
        self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        self.error = None;
        self.apply_font_size(cx);
        self.sync_workspace_fs(cx);
        self.record_last_session();
        self.persist_state();
        self.persist_layouts(cx);
        if self.active_connection.is_connected() {
            self.ensure_remote_workspace(cx);
            self.scan_agents(cx);
        }
        cx.notify();
        let _ = window;
    }

    /// A moved pane carries its old root's subscription; drop it and subscribe
    /// from this window. Every pane of the host is included, not only the
    /// active workspace's, because a background split still publishes metadata
    /// that the sidebar reads when it becomes visible again.
    fn resubscribe_handover_panes(&mut self, cx: &mut Context<Self>) {
        for pane in self.panes.values_mut() {
            pane.subscription = None;
        }
        for space in self.spaces.values_mut() {
            for pane in space.panes.values_mut() {
                pane.subscription = None;
            }
        }
        let active: Vec<(String, Entity<TerminalView>)> = self
            .panes
            .iter()
            .map(|(id, pane)| (id.clone(), pane.view.clone()))
            .collect();
        let hidden: Vec<(String, Entity<TerminalView>)> = self
            .spaces
            .values()
            .flat_map(|space| {
                space
                    .panes
                    .iter()
                    .map(|(id, pane)| (id.clone(), pane.view.clone()))
            })
            .collect();
        for (pane_id, view) in active.into_iter().chain(hidden) {
            let subscription = self.subscribe_terminal_events(&pane_id, &view, cx);
            if let Some(pane) = self.panes.get_mut(&pane_id) {
                pane.subscription = Some(subscription);
            } else if let Some(pane) = self
                .spaces
                .values_mut()
                .find_map(|space| space.panes.get_mut(&pane_id))
            {
                pane.subscription = Some(subscription);
            }
        }
    }

    /// Aggregate every host of the window for the workspace tree. The active
    /// host's rows use the live flat state; a stashed host uses its `spaces`,
    /// so a background agent still raises the right capsule.
    pub(super) fn host_summaries(&self) -> Vec<HostSummary> {
        let active_id = self.active_host_id();
        let mut out = Vec::new();
        for id in &self.host_order {
            let Some(identity) = self.identity_for(id) else {
                continue;
            };
            let is_active = active_id.as_deref() == Some(id.as_str());
            let (connection, workspaces, nodes) = if is_active {
                let workspaces = self.workspace_summaries();
                let nodes = workspace_nodes(&self.workspaces, &workspaces);
                (self.active_connection, workspaces, nodes)
            } else if let Some(slot) = self.hosts.get(id) {
                let workspaces = summaries_in_state(&slot.state);
                let nodes = workspace_nodes(&slot.state.workspaces, &workspaces);
                (slot.connection, workspaces, nodes)
            } else {
                continue;
            };
            let attention = workspaces.iter().map(|summary| summary.attention).sum();
            let tone = if workspaces
                .iter()
                .any(|summary| summary.attention > 0 && summary.tone == theme::Tone::Danger)
            {
                theme::Tone::Danger
            } else if attention > 0 {
                theme::Tone::Warn
            } else {
                theme::Tone::Muted
            };
            out.push(HostSummary {
                identity,
                connection,
                active: is_active,
                collapsed: self.collapsed_hosts.contains(id),
                ever_connected: is_active
                    || self.hosts.get(id).is_some_and(|slot| slot.ever_connected),
                attention,
                tone,
                workspaces,
                nodes,
            });
        }
        out
    }

    /// The navigable rows of the sidebar tree, in paint order. `RowNav`
    /// indexes this list; the sidebar builds its rows in the same order.
    pub(super) fn sidebar_rows(&self) -> Vec<SidebarRow> {
        let hosts = self.host_summaries();
        let multi_host = hosts.len() > 1;
        let mut rows = Vec::new();
        if multi_host {
            for host in &hosts {
                let host_id = host.identity.id();
                rows.push(SidebarRow::Host(host_id.clone()));
                if host.collapsed || !(host.connection.is_connected() || host.ever_connected) {
                    continue;
                }
                push_workspace_nodes(&mut rows, Some(&host_id), &host.nodes);
            }
        } else if let Some(host) = hosts.first() {
            let host_id = host.identity.id();
            push_workspace_nodes(&mut rows, Some(&host_id), &host.nodes);
        } else {
            let summaries = self.workspace_summaries();
            let nodes = workspace_nodes(&self.workspaces, &summaries);
            push_workspace_nodes(&mut rows, None, &nodes);
        }
        rows
    }

    /// Up/Down/Home/End move the sidebar cursor; Enter activates the row,
    /// Left/Right collapse or expand a host. Only runs when the sidebar list
    /// owns the keyboard (clicking the list focuses it).
    pub(super) fn handle_workspace_tree_key(
        &mut self,
        row_key: kit::RowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.sidebar_rows();
        let Some(transition) = self.workspace_nav.handle(row_key, rows.len()) else {
            return;
        };
        match transition {
            kit::RowTransition::Move(_) => cx.notify(),
            kit::RowTransition::Activate(index) => match rows.get(index) {
                Some(SidebarRow::Host(host_id)) => {
                    let host_id = host_id.clone();
                    self.open_host(&host_id, window, cx);
                }
                // Enter on a group toggles it, like the disclosure arrow.
                Some(SidebarRow::Group { host, id }) => {
                    let host = host.clone();
                    let id = id.clone();
                    self.toggle_group_collapsed_on(host.as_deref(), &id, cx);
                }
                Some(SidebarRow::Workspace { host, id }) => {
                    let id = id.clone();
                    match host {
                        Some(host) => {
                            let host = host.clone();
                            self.open_workspace_on_host(&host, &id, window, cx);
                        }
                        None => self.switch_workspace(&id, window, cx),
                    }
                }
                None => {}
            },
            kit::RowTransition::Toggle(index, expand) => match rows.get(index) {
                Some(SidebarRow::Host(host_id)) => {
                    let host_id = host_id.clone();
                    let open = !self.collapsed_hosts.contains(&host_id);
                    if open != expand {
                        self.toggle_host_collapsed(&host_id, cx);
                    }
                }
                Some(SidebarRow::Group { host, id }) => {
                    let host = host.clone();
                    let id = id.clone();
                    let open = !self
                        .group_is_collapsed_on(host.as_deref(), &id)
                        .unwrap_or(false);
                    if open != expand {
                        self.toggle_group_collapsed_on(host.as_deref(), &id, cx);
                    }
                }
                // Left on a workspace row goes back up to its group row, or
                // its host row when it is not grouped.
                Some(SidebarRow::Workspace { .. }) if !expand => {
                    if let Some(parent) = rows[..index].iter().rposition(|row| {
                        matches!(row, SidebarRow::Host(_) | SidebarRow::Group { .. })
                    }) {
                        self.workspace_nav.set_cursor(Some(parent));
                        cx.notify();
                    }
                }
                _ => {}
            },
            kit::RowTransition::ContextMenu(_) => {}
        }
    }

    /// Open the confirmation dialog for a host lifecycle action.
    pub(super) fn request_host_action(
        &mut self,
        action: PendingHostAction,
        cx: &mut Context<Self>,
    ) {
        self.pending_host_action = Some(action);
        cx.notify();
    }

    pub(super) fn cancel_host_action(&mut self, cx: &mut Context<Self>) {
        self.pending_host_action = None;
        cx.notify();
    }

    /// `(identity, workspace count, live session count)` for a confirmation
    /// dialog. Sessions come from the live spaces; a disconnected host has
    /// none, so its stored pane count is reported instead.
    pub(super) fn host_stats(&self, host_id: &str) -> Option<(HostIdentity, usize, usize)> {
        let identity = self.identity_for(host_id)?;
        let is_active = self.active_host_id().as_deref() == Some(host_id);
        let (workspaces, sessions) = if is_active {
            let sessions = self.panes.len()
                + self
                    .spaces
                    .values()
                    .map(|space| space.panes.len())
                    .sum::<usize>();
            (self.workspaces.workspaces().len(), sessions)
        } else {
            let slot = self.hosts.get(host_id)?;
            let sessions = slot
                .state
                .spaces
                .values()
                .map(|space| space.panes.len())
                .sum::<usize>();
            let sessions = if sessions == 0 {
                slot.state
                    .stored_layouts
                    .spaces
                    .values()
                    .map(|stored| {
                        stored
                            .layout
                            .tabs
                            .iter()
                            .flat_map(|tab| tab.leaves())
                            .filter(|pane_id| stored.panes.contains_key(*pane_id))
                            .count()
                    })
                    .sum()
            } else {
                sessions
            };
            (slot.state.workspaces.workspaces().len(), sessions)
        };
        Some((identity, workspaces, sessions))
    }

    pub(super) fn confirm_host_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(action) = self.pending_host_action.take() else {
            return;
        };
        match action {
            PendingHostAction::Disconnect(host) => {
                self.disconnect_host(&host, window, cx);
            }
            PendingHostAction::CloseAll(host) => {
                self.close_all_on_host(&host, window, cx);
            }
            PendingHostAction::PopOut(host) => {
                self.pop_out_host(&host, window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_host_collapsed(&mut self, host_id: &str, cx: &mut Context<Self>) {
        if !self.collapsed_hosts.remove(host_id) {
            self.collapsed_hosts.insert(host_id.to_string());
        }
        cx.notify();
    }

    /// Switch the window's active host. The outgoing host's sessions keep
    /// running in `hosts`; only its frames stop until it is shown again.
    pub(super) fn switch_host(
        &mut self,
        host_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_host_id().as_deref() == Some(host_id) {
            return;
        }
        self.reset_editor_drawer();
        let Some(mut target) = self.hosts.remove(host_id) else {
            return;
        };
        // Invalidate async work that belongs to the host being left: a home
        // adoption or a half-connected session must not land in the next
        // host's layout.
        self.remote_home_generation = self.remote_home_generation.wrapping_add(1);
        self.remote_backend_generation = self.remote_backend_generation.wrapping_add(1);
        self.discard_pending_remote_session();
        self.reset_remote_picker();
        self.remote_fs_error = None;
        self.persist_layouts(cx);
        self.persist_workspace_state();
        let was_connected = self.remote.is_some();
        if let Some(current) = self.active_host.clone() {
            let current_id = current.id();
            let state = HostState::take_active(self);
            self.hosts.insert(
                current_id,
                HostSlot {
                    identity: current,
                    connection: if was_connected {
                        HostConnection::Connected
                    } else {
                        HostConnection::Disconnected
                    },
                    error: self.active_connection_error.take(),
                    ever_connected: true,
                    state,
                },
            );
        }
        self.editor_open_seq = self.editor_open_seq.wrapping_add(1);
        self.reset_file_operation_state(cx);
        self.active_host = Some(target.identity.clone());
        self.active_connection = target.connection;
        self.active_connection_error = target.error.take();
        target.state.install(self);
        self.install_active_space();
        self.remote_fs_pending = None;
        self.remote_fs_retry_pane = None;
        self.remote_fs_retries = 0;
        self.remote_agents_scanning = false;
        self.error = None;
        // A connected host with no tab in its active workspace gets one, just
        // like switching to an empty workspace inside one host.
        if self.remote.is_some() && self.layout.tabs.is_empty() {
            if self.workspaces.active_id().is_some() {
                self.spawn_local_tab(window, cx);
            } else {
                self.open_remote_home_workspace(window, cx);
            }
        }
        self.sync_pane_visibility();
        self.focus_pending = self.layout.active().and_then(|tab| tab.active_pane.clone());
        if let Some(pane_id) = self.focus_pending.clone()
            && let Some(pane) = self.panes.get(&pane_id)
        {
            let focus = pane.view.read(cx).focus_handle().clone();
            window.focus(&focus, cx);
        }
        self.apply_font_size(cx);
        self.sync_workspace_fs(cx);
        self.ensure_remote_workspace(cx);
        self.record_last_session();
        self.persist_state();
        self.persist_layouts(cx);
        self.scan_agents(cx);
        cx.notify();
    }

    /// A workspace row was clicked. The active host switches directly; a
    /// background connected host is installed first; a disconnected host is
    /// reconnected and the workspace opens when the connection lands.
    pub(super) fn open_workspace_on_host(
        &mut self,
        host_id: &str,
        workspace_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_host_id().as_deref() == Some(host_id) {
            if self.host_is_connected(host_id) {
                self.switch_workspace(workspace_id, window, cx);
            } else {
                self.pending_host_request = Some((
                    host_id.to_string(),
                    HostRequest::OpenWorkspace(workspace_id.to_string()),
                ));
                self.reconnect_host(host_id, window, cx);
            }
            return;
        }
        if self.host_is_connected(host_id) {
            self.switch_host(host_id, window, cx);
            self.switch_workspace(workspace_id, window, cx);
        } else {
            self.pending_host_request = Some((
                host_id.to_string(),
                HostRequest::OpenWorkspace(workspace_id.to_string()),
            ));
            self.reconnect_host(host_id, window, cx);
        }
    }

    /// A host row was clicked: activate it, or connect it when it is offline.
    pub(super) fn open_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_host_id().as_deref() == Some(host_id) {
            if !self.host_is_connected(host_id) {
                self.reconnect_host(host_id, window, cx);
            }
            return;
        }
        if self.host_is_connected(host_id) {
            self.switch_host(host_id, window, cx);
        } else {
            self.pending_host_request = Some((host_id.to_string(), HostRequest::Activate));
            self.reconnect_host(host_id, window, cx);
        }
    }

    /// Open a new workspace on the host that owns the clicked menu item.
    pub(super) fn request_new_workspace_on_host(
        &mut self,
        host_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_host_id().as_deref() == Some(host_id) {
            if self.host_is_connected(host_id) {
                self.open_workspace_modal(window, cx);
            } else {
                self.pending_host_request = Some((
                    host_id.to_string(),
                    HostRequest::NewWorkspace { group: None },
                ));
                self.reconnect_host(host_id, window, cx);
            }
            return;
        }
        if self.host_is_connected(host_id) {
            self.switch_host(host_id, window, cx);
            self.open_workspace_modal(window, cx);
        } else {
            self.pending_host_request = Some((
                host_id.to_string(),
                HostRequest::NewWorkspace { group: None },
            ));
            self.reconnect_host(host_id, window, cx);
        }
    }

    /// Open the new-workspace dialog for a group: the workspace joins the
    /// group once it is created. A disconnected host carries the group through
    /// the reconnect request so the intent survives the connection.
    pub(super) fn request_new_workspace_in_group(
        &mut self,
        host_id: Option<&str>,
        group_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host_id) = host_id else {
            self.open_workspace_modal(window, cx);
            self.pending_workspace_group = Some((None, group_id.to_string()));
            return;
        };
        let request = HostRequest::NewWorkspace {
            group: Some(group_id.to_string()),
        };
        if self.active_host_id().as_deref() != Some(host_id) {
            if !self.host_is_connected(host_id) {
                self.pending_host_request = Some((host_id.to_string(), request));
                self.reconnect_host(host_id, window, cx);
                return;
            }
            self.switch_host(host_id, window, cx);
        }
        if self.active_host_id().as_deref() != Some(host_id) {
            return;
        }
        if !self.host_is_connected(host_id) {
            // Active but offline (a disconnect while this row was clicked).
            self.pending_host_request = Some((host_id.to_string(), request));
            self.reconnect_host(host_id, window, cx);
            return;
        }
        self.open_workspace_modal(window, cx);
        self.pending_workspace_group = Some((Some(host_id.to_string()), group_id.to_string()));
    }

    /// Reconnect a host that is already registered (a restored row, or a host
    /// that was disconnected). Known credentials connect immediately; a
    /// missing secret opens the SSH form prefilled so the next Connect merges
    /// into this same window.
    pub(super) fn reconnect_host(
        &mut self,
        host_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host_is_connected(host_id)
            || self.host_connection(host_id) == Some(HostConnection::Connecting)
        {
            return;
        }
        let Some(identity) = self.identity_for(host_id) else {
            return;
        };
        self.set_host_connection(host_id, HostConnection::Connecting, None);
        cx.notify();
        let saved = self
            .connections
            .find_saved(&identity.host, identity.port, &identity.user)
            .cloned();
        match saved {
            Some(saved) if self.connections.can_connect_saved(&saved) => {
                self.connect_saved_session(saved, window, cx);
            }
            Some(saved) => {
                self.apply_saved_ssh(&saved, cx);
                self.show_ssh_picker = false;
                self.show_ssh = true;
                self.ssh.error = Some(
                    self.tr("Enter the password for this host.", "请输入该主机的密码。")
                        .to_string(),
                );
                self.focus_ssh_secret(window, cx);
                cx.notify();
            }
            None => {
                self.fill_ssh_account(&identity.user, &identity.host, identity.port, cx);
                self.show_ssh_picker = false;
                self.show_ssh = true;
                self.ssh.error = None;
                self.focus_ssh_secret(window, cx);
                cx.notify();
            }
        }
    }

    /// Run the action the sidebar queued for a host that just connected.
    pub(super) fn resume_pending_host_request(
        &mut self,
        host_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((pending_host, request)) = self.pending_host_request.take() else {
            return;
        };
        if pending_host != host_id {
            // The connection that landed was for another host; keep the
            // request for the host it belongs to.
            self.pending_host_request = Some((pending_host, request));
            return;
        }
        match request {
            HostRequest::Activate => {}
            HostRequest::NewWorkspace { group } => {
                self.open_workspace_modal(window, cx);
                if let Some(group) = group {
                    self.pending_workspace_group = Some((Some(host_id.to_string()), group));
                }
            }
            HostRequest::OpenWorkspace(workspace_id) => {
                self.switch_workspace(&workspace_id, window, cx);
            }
        }
    }

    /// Disconnect one host: end its sessions, drop its control channel and
    /// keep its workspaces (they show as disconnected rows).
    pub(super) fn disconnect_host(
        &mut self,
        host_id: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_host_id().as_deref() == Some(host_id) {
            self.remote_home_generation = self.remote_home_generation.wrapping_add(1);
            self.remote_backend_generation = self.remote_backend_generation.wrapping_add(1);
            self.discard_pending_remote_session();
            if self.host_has_dirty_editors(host_id) {
                self.error = Some(
                    self.tr(
                        "Save or close the unsaved files before disconnecting this host.",
                        "断开该主机前，请先保存或关闭其中未保存的文件。",
                    )
                    .to_string(),
                );
                cx.notify();
                return;
            }
            self.persist_layouts(cx);
            self.persist_workspace_state();
            for pane in self.panes.values() {
                pane.session.kill();
            }
            self.panes.clear();
            for space in self.spaces.values() {
                for pane in space.panes.values() {
                    pane.session.kill();
                }
            }
            self.spaces.clear();
            self.layout = Layout::new();
            self.editors.clear();
            self.active_editor = 0;
            self.nav = NavigationHistory::default();
            self.remote = None;
            self.active_connection = HostConnection::Disconnected;
            self.active_connection_error = None;
            self.remote_fs_pending = None;
            self.remote_agents.clear();
            self.remote_agents_root = None;
            self.error = None;
        } else if let Some(slot) = self.hosts.get_mut(host_id) {
            if slot
                .state
                .spaces
                .values()
                .any(|space| space.editors.iter().any(|editor| editor.dirty()))
            {
                self.error = Some(
                    self.tr(
                        "Save or close the unsaved files before disconnecting this host.",
                        "断开该主机前，请先保存或关闭其中未保存的文件。",
                    )
                    .to_string(),
                );
                cx.notify();
                return;
            }
            slot.state.kill_sessions();
            slot.connection = HostConnection::Disconnected;
            slot.error = None;
        }
        self.record_last_session();
        cx.notify();
    }

    /// Unsaved buffers that belong to one host only. A dirty buffer on another
    /// host must not block disconnecting this one.
    fn host_has_dirty_editors(&self, host_id: &str) -> bool {
        if self.active_host_id().as_deref() == Some(host_id) {
            return self.editors.iter().any(|editor| editor.dirty())
                || self
                    .spaces
                    .values()
                    .any(|space| space.editors.iter().any(|editor| editor.dirty()));
        }
        self.hosts.get(host_id).is_some_and(|slot| {
            slot.state
                .spaces
                .values()
                .any(|space| space.editors.iter().any(|editor| editor.dirty()))
        })
    }

    /// Close every workspace of one host and remove the host from the window.
    pub(super) fn close_all_on_host(
        &mut self,
        host_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host_has_dirty_editors(host_id) {
            self.error = Some(
                self.tr(
                    "Save or close the unsaved files before closing these workspaces.",
                    "关闭这些工作区前，请先保存或关闭其中未保存的文件。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        self.remote_home_generation = self.remote_home_generation.wrapping_add(1);
        self.remote_backend_generation = self.remote_backend_generation.wrapping_add(1);
        self.discard_pending_remote_session();
        let is_active = self.active_host_id().as_deref() == Some(host_id);
        if is_active {
            let ids: Vec<String> = self
                .workspaces
                .workspaces()
                .iter()
                .map(|workspace| workspace.id.clone())
                .collect();
            for pane in self.panes.values() {
                pane.session.kill();
            }
            for space in self.spaces.values() {
                for pane in space.panes.values() {
                    pane.session.kill();
                }
            }
            for id in &ids {
                let _ = std::fs::remove_file(self.hot_exit_path(id));
                self.stored_layouts.spaces.remove(id);
                self.workspace_states.workspaces.remove(id);
                let _ = self.workspaces.remove(id);
            }
            self.persist_state();
            self.persist_workspace_state();
            self.flush_layouts();
            self.layout = Layout::new();
            self.panes.clear();
            self.spaces.clear();
            self.editors.clear();
            self.active_editor = 0;
            self.remote = None;
        } else if let Some(mut slot) = self.hosts.remove(host_id) {
            for space in slot.state.spaces.values() {
                for pane in space.panes.values() {
                    pane.session.kill();
                }
            }
            slot.state.spaces.clear();
            remove_all_state_workspaces(&mut slot.state);
        }
        self.hosts.remove(host_id);
        self.host_order.retain(|id| id != host_id);
        self.collapsed_hosts.remove(host_id);
        if is_active {
            self.active_host = None;
            self.active_connection = HostConnection::Disconnected;
            self.advance_after_host_removed(window, cx);
        }
        self.record_last_session();
        cx.notify();
    }

    /// Move a whole host to a new window without reconnecting. The sessions,
    /// terminal views and editor buffers are handed over as-is.
    pub(super) fn pop_out_host(
        &mut self,
        host_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host_has_dirty_editors(host_id) {
            self.error = Some(
                self.tr(
                    "Save or close the unsaved files before moving this host.",
                    "移动该主机前，请先保存或关闭其中未保存的文件。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        self.remote_home_generation = self.remote_home_generation.wrapping_add(1);
        let is_active = self.active_host_id().as_deref() == Some(host_id);
        let slot = if is_active {
            let Some(identity) = self.active_host.clone() else {
                return;
            };
            self.persist_layouts(cx);
            self.persist_workspace_state();
            let was_connected = self.remote.is_some();
            // `take_active` already moved the active workspace into `spaces`.
            let state = HostState::take_active(self);
            HostSlot {
                identity,
                connection: if was_connected {
                    HostConnection::Connected
                } else {
                    HostConnection::Disconnected
                },
                error: self.active_connection_error.take(),
                ever_connected: true,
                state,
            }
        } else {
            let Some(slot) = self.hosts.remove(host_id) else {
                return;
            };
            slot
        };
        let order_index = self.host_order.iter().position(|id| id == host_id);
        self.host_order.retain(|id| id != host_id);
        self.collapsed_hosts.remove(host_id);
        let identity = slot.identity.clone();
        let title = format!("{} — {}", cob_brand::NAME, identity.label());
        let options = self.window_options(title, cx);
        // Keep a handle on the slot until the window exists. If the platform
        // refuses to open it, the host (and its live sessions) is installed
        // back instead of being dropped with the failed closure.
        let handover = Rc::new(RefCell::new(Some(slot)));
        let handover_for_window = handover.clone();
        let window_handle = cx.open_window(options, move |window, cx| {
            let slot = handover_for_window
                .borrow_mut()
                .take()
                .expect("handover slot is consumed once");
            cx.new(|cx| CobDeckApp::new_handover(window, cx, slot))
        });
        match window_handle {
            Ok(handle) => {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
            Err(error) => {
                if let Some(slot) = handover.borrow_mut().take() {
                    let id = slot.identity.id();
                    if is_active {
                        slot.state.install(self);
                        self.install_active_space();
                        self.sync_pane_visibility();
                        self.focus_pending =
                            self.layout.active().and_then(|tab| tab.active_pane.clone());
                    } else {
                        self.hosts.insert(id.clone(), slot);
                    }
                    let index = order_index.unwrap_or(self.host_order.len());
                    self.host_order.insert(index.min(self.host_order.len()), id);
                }
                self.error = Some(format!(
                    "{}: {error}",
                    self.tr(
                        "Cannot move the host to a new window",
                        "无法把主机移到新窗口"
                    )
                ));
                cx.notify();
                return;
            }
        }
        if is_active {
            self.active_host = None;
            self.active_connection = HostConnection::Disconnected;
            self.advance_after_host_removed(window, cx);
        }
        // The new window recorded itself as the active session; leave its
        // record alone even when the old window still has other hosts.
        cx.notify();
    }

    /// On exit: write the dirty buffers of every background host to that
    /// host's own `backups/` directory. The active host's backups are written
    /// by [`CobDeckApp::write_hot_exit_backups`].
    pub(super) fn write_stashed_host_backups(&self) {
        if !self.settings.editor.hot_exit {
            return;
        }
        for slot in self.hosts.values() {
            for (workspace_id, space) in &slot.state.spaces {
                write_backup_file(
                    &storage::backup(&slot.state.state_path, workspace_id),
                    &space.editors,
                );
            }
        }
    }

    /// On exit: land a background host's pending layout/editor state. The
    /// active host uses the window's debounced writers; a background host has
    /// no pending timer, so its snapshots are written directly.
    pub(super) fn flush_stashed_hosts(&self) {
        for slot in self.hosts.values() {
            let mut store = slot.state.stored_layouts.clone();
            for (workspace_id, space) in &slot.state.spaces {
                store.spaces.insert(
                    workspace_id.clone(),
                    snapshot_space(&space.layout, &space.panes),
                );
            }
            let merged = merge_layout_changes(
                load_layout_store(&slot.state.state_path),
                &slot.state.layouts_flushed,
                &store,
            );
            let _ = save_layout_store(&slot.state.state_path, &merged);
            // Editor state is merged so another window that has the same host
            // open does not lose its entries.
            let mut states = load_workspace_states(&slot.state.workspace_state_path);
            for (workspace_id, state) in &slot.state.workspace_states.workspaces {
                if slot
                    .state
                    .workspace_states_saved
                    .workspaces
                    .get(workspace_id)
                    != Some(state)
                {
                    states
                        .workspaces
                        .insert(workspace_id.clone(), state.clone());
                }
            }
            let _ = save_workspace_states(&slot.state.workspace_state_path, &states);
        }
    }

    /// After the active (or only) host leaves the window: install the next
    /// one, or close a window that no longer has a host.
    fn advance_after_host_removed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.layout = Layout::new();
        self.panes.clear();
        self.editors.clear();
        self.active_editor = 0;
        self.nav = NavigationHistory::default();
        self.spaces.clear();
        let next = self.host_order.first().cloned();
        match next {
            Some(next) => self.switch_host(&next, window, cx),
            None => {
                // The host list lives on disk; the empty window has nothing
                // left to show and would keep a dead tab bar alive. Its state
                // was taken (and written) before the host left, so there is
                // nothing left to flush here.
                window.remove_window();
            }
        }
    }
}

/// Turn one host's per-workspace summaries into the grouped tree the sidebar
/// paints: top-level rows interleaved with group rows that carry their members
/// in the order the group stores.
pub(super) fn workspace_nodes(
    workspaces: &WorkspaceSet,
    summaries: &[WorkspaceSummary],
) -> Vec<WorkspaceNode> {
    let by_id: HashMap<&str, &WorkspaceSummary> = summaries
        .iter()
        .map(|summary| (summary.id.as_str(), summary))
        .collect();
    let mut nodes = Vec::with_capacity(workspaces.sidebar_nodes().len());
    for node in workspaces.sidebar_nodes() {
        match node {
            SidebarNode::Workspace { id } => {
                if let Some(summary) = by_id.get(id.as_str()) {
                    nodes.push(WorkspaceNode::Workspace((*summary).clone()));
                }
            }
            SidebarNode::Group { id } => {
                let Some(group) = workspaces.group(id) else {
                    continue;
                };
                let members: Vec<WorkspaceSummary> = group
                    .members()
                    .iter()
                    .filter_map(|member| by_id.get(member.as_str()).map(|s| (*s).clone()))
                    .collect();
                let attention = members.iter().map(|summary| summary.attention).sum();
                let tone = members
                    .iter()
                    .map(|summary| summary.tone)
                    .max_by_key(|tone| tone_rank(*tone))
                    .unwrap_or(theme::Tone::Muted);
                nodes.push(WorkspaceNode::Group(WorkspaceGroupSummary {
                    id: id.clone(),
                    name: group.name.clone(),
                    collapsed: group.collapsed,
                    attention,
                    tone,
                    members,
                }));
            }
        }
    }
    nodes
}

/// Status priority for a group dot, identical to `StatusTally::tone`:
/// attention (Danger) > finished-unread (Success) > working (Warn) > quiet.
fn tone_rank(tone: theme::Tone) -> u8 {
    match tone {
        theme::Tone::Danger => 4,
        theme::Tone::Success => 3,
        theme::Tone::Warn => 2,
        theme::Tone::Info | theme::Tone::Accent => 1,
        theme::Tone::Muted | theme::Tone::Faint | theme::Tone::Custom(_) => 0,
    }
}

/// The navigable rows for one host's tree, in paint order. A collapsed group
/// hides its members from the keyboard exactly as it hides them on screen.
fn push_workspace_nodes(rows: &mut Vec<SidebarRow>, host: Option<&str>, nodes: &[WorkspaceNode]) {
    let host = host.map(str::to_string);
    for node in nodes {
        match node {
            WorkspaceNode::Workspace(summary) => rows.push(SidebarRow::Workspace {
                host: host.clone(),
                id: summary.id.clone(),
            }),
            WorkspaceNode::Group(group) => {
                rows.push(SidebarRow::Group {
                    host: host.clone(),
                    id: group.id.clone(),
                });
                if !group.collapsed {
                    for summary in &group.members {
                        rows.push(SidebarRow::Workspace {
                            host: host.clone(),
                            id: summary.id.clone(),
                        });
                    }
                }
            }
        }
    }
}

/// Per-workspace summaries for a host that is not active, or for the active
/// host through its flat fields. Kept as one function so the sidebar's rows
/// cannot drift between the two paths.
pub(super) fn summaries_for(
    workspaces: &WorkspaceSet,
    active_id: Option<&str>,
    active_live: Option<(&Layout, &HashMap<String, PaneRuntime>)>,
    spaces: &HashMap<String, SpaceRuntime>,
    stored: &LayoutStore,
) -> Vec<WorkspaceSummary> {
    workspaces
        .workspaces()
        .iter()
        .map(|workspace| {
            let is_active = active_id == Some(workspace.id.as_str());
            // A background host keeps its last active workspace in `spaces`
            // (`HostState::take_active` stashes it there), so `active_live`
            // being `None` is not "no live handle": the stashed space is the
            // live runtime and must win over the stored layout.
            let stashed = spaces
                .get(&workspace.id)
                .map(|space| (&space.layout, &space.panes));
            let live = if is_active {
                active_live.or(stashed)
            } else {
                stashed
            };
            let Some((layout, panes)) = live else {
                // No live handle: count the panes the stored layout remembers
                // and report the state as unknown.
                let total = stored
                    .spaces
                    .get(&workspace.id)
                    .map(|stored| {
                        stored
                            .layout
                            .tabs
                            .iter()
                            .flat_map(|tab| tab.leaves())
                            .filter(|pane_id| stored.panes.contains_key(*pane_id))
                            .count()
                    })
                    .unwrap_or(0);
                return WorkspaceSummary {
                    id: workspace.id.clone(),
                    attention: 0,
                    total,
                    tone: theme::Tone::Muted,
                };
            };
            let mut tally = StatusTally::default();
            for tab in &layout.tabs {
                for pane_id in tab.leaves() {
                    let Some(pane) = panes.get(pane_id) else {
                        continue;
                    };
                    let meta = pane.session.meta();
                    let has_agent = meta.agent.is_some();
                    if sidebar_session_visible(workspace.show_terminals, has_agent) {
                        tally.add(meta.status);
                        // A result on screen is already being read; the actor
                        // acknowledgment arrives a beat later, so hide it here
                        // as well instead of flashing a count for one frame.
                        if has_agent && meta.finished_unread && !pane.visible {
                            tally.add_finished();
                        }
                    } else {
                        // Hidden terminal panes still count as sessions of the
                        // workspace; they just cannot raise a capsule.
                        tally.total += 1;
                    }
                }
            }
            WorkspaceSummary {
                id: workspace.id.clone(),
                attention: tally.attention(),
                total: tally.total,
                tone: tally.tone(),
            }
        })
        .collect()
}

/// Remove every workspace of a background host and persist that host's three
/// stores. The active host's equivalent goes through the app's debounced
/// writers so the layout snapshot stays consistent.
fn remove_all_state_workspaces(state: &mut HostState) {
    let ids: Vec<String> = state
        .workspaces
        .workspaces()
        .iter()
        .map(|workspace| workspace.id.clone())
        .collect();
    for id in &ids {
        let _ = std::fs::remove_file(storage::backup(&state.state_path, id));
        state.stored_layouts.spaces.remove(id);
        state.workspace_states.workspaces.remove(id);
        let _ = state.workspaces.remove(id);
    }
    let _ = state
        .workspaces
        .save_merging(&state.state_path, &state.workspaces_baseline);
    state.workspaces_baseline = state.workspaces.clone();
    let _ = save_layout_store(&state.state_path, &state.stored_layouts);
    state.layouts_flushed = state.stored_layouts.clone();
    let _ = save_workspace_states(&state.workspace_state_path, &state.workspace_states);
    state.workspace_states_saved = state.workspace_states.clone();
}

fn summaries_in_state(state: &HostState) -> Vec<WorkspaceSummary> {
    summaries_for(
        &state.workspaces,
        state.workspaces.active_id(),
        None,
        &state.spaces,
        &state.stored_layouts,
    )
}

/// Move an id immediately before or after a target id. Keeping this pure makes
/// host and session ordering use the same insertion semantics.
fn move_id_order(ids: &mut Vec<String>, id: &str, target_id: &str, after_target: bool) -> bool {
    let Some(source_index) = ids.iter().position(|candidate| candidate == id) else {
        return false;
    };
    let Some(target_index) = ids.iter().position(|candidate| candidate == target_id) else {
        return false;
    };
    if source_index == target_index {
        return false;
    }
    let mut insertion_index = target_index + usize::from(after_target);
    if source_index < insertion_index {
        insertion_index -= 1;
    }
    let unchanged = insertion_index == source_index;
    let moved = ids.remove(source_index);
    ids.insert(insertion_index.min(ids.len()), moved);
    !unchanged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_identity_keys_include_user_and_port() {
        let default_port = HostIdentity::new("root", "10.0.0.1", 22);
        let other_port = HostIdentity::new("root", "10.0.0.1", 2222);
        let other_user = HostIdentity::new("dev", "10.0.0.1", 22);
        assert_ne!(default_port.id(), other_port.id());
        assert_ne!(default_port.id(), other_user.id());
        assert_eq!(default_port.address(), "10.0.0.1");
        assert_eq!(other_port.address(), "10.0.0.1:2222");
        assert_eq!(default_port.label(), "root@10.0.0.1");
    }

    #[test]
    fn workspace_nodes_keep_group_order_and_aggregate_the_worst_tone() {
        let mut set = WorkspaceSet::default();
        let a = set.add_remote("/srv/a").unwrap().id;
        let b = set.add_remote("/srv/b").unwrap().id;
        let c = set.add_remote("/srv/c").unwrap().id;
        let group = set.create_group("Work");
        assert!(set.move_workspace_into_group(&a, &group.id));
        assert!(set.move_workspace_into_group(&b, &group.id));

        let summaries = vec![
            WorkspaceSummary {
                id: a.clone(),
                attention: 1,
                total: 2,
                tone: theme::Tone::Warn,
            },
            WorkspaceSummary {
                id: b.clone(),
                attention: 0,
                total: 1,
                tone: theme::Tone::Success,
            },
            WorkspaceSummary {
                id: c.clone(),
                attention: 0,
                total: 1,
                tone: theme::Tone::Muted,
            },
        ];
        let nodes = workspace_nodes(&set, &summaries);
        assert_eq!(nodes.len(), 2);
        match &nodes[0] {
            WorkspaceNode::Workspace(summary) => assert_eq!(summary.id, c),
            _ => panic!("the ungrouped workspace is the first top-level row"),
        }
        match &nodes[1] {
            WorkspaceNode::Group(group) => {
                assert_eq!(group.name, "Work");
                assert_eq!(
                    group
                        .members
                        .iter()
                        .map(|member| member.id.as_str())
                        .collect::<Vec<_>>(),
                    [a.as_str(), b.as_str()]
                );
                assert_eq!(group.attention, 1);
                // A finished result outranks a working sibling, exactly like
                // a workspace row.
                assert_eq!(group.tone, theme::Tone::Success);
            }
            _ => panic!("the group is the second top-level row"),
        }
    }

    #[test]
    fn host_order_moves_use_before_and_after_edges() {
        let mut order = vec!["a".into(), "b".into(), "c".into()];
        assert!(move_id_order(&mut order, "a", "c", true));
        assert_eq!(order, ["b", "c", "a"]);
        assert!(move_id_order(&mut order, "a", "b", true));
        assert_eq!(order, ["b", "a", "c"]);
        assert!(move_id_order(&mut order, "a", "b", false));
        assert_eq!(order, ["a", "b", "c"]);
        assert!(!move_id_order(&mut order, "a", "b", false));
        assert!(!move_id_order(&mut order, "missing", "b", false));
    }

    #[test]
    fn a_workspace_without_live_sessions_counts_its_stored_panes() {
        let mut workspaces = WorkspaceSet::default();
        let workspace = workspaces.add_remote("/srv/app").unwrap();
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new(
            "t1".to_string(),
            "1".to_string(),
            "p1".to_string(),
        ));
        let mut panes = HashMap::new();
        panes.insert(
            "p1".to_string(),
            StoredPane {
                title: "shell".to_string(),
                local: false,
                cwd: None,
                program: None,
                args: Vec::new(),
                ssh: None,
            },
        );
        let mut stored = LayoutStore::default();
        stored
            .spaces
            .insert(workspace.id.clone(), StoredSpace { layout, panes });

        let summaries = summaries_for(
            &workspaces,
            workspaces.active_id(),
            None,
            &HashMap::new(),
            &stored,
        );
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].total, 1);
        assert_eq!(summaries[0].attention, 0);
        assert_eq!(summaries[0].tone, theme::Tone::Muted);
    }

    /// A background host's last active workspace was stashed into `spaces` by
    /// `take_active`, so it has a live runtime even though the caller has no
    /// flat `active_live`. Reading the stored layout instead silently drops
    /// the agent status the row should show.
    #[test]
    fn a_background_host_reads_its_active_workspace_from_spaces() {
        let mut workspaces = WorkspaceSet::default();
        let workspace = workspaces.add_remote("/srv/app").unwrap();

        // The stored layout still remembers one pane; the live space is bare.
        // Which source was read is therefore visible in `total`.
        let mut stored_layout = Layout::new();
        stored_layout.add_tab(TabLayout::new(
            "t1".to_string(),
            "1".to_string(),
            "p1".to_string(),
        ));
        let mut stored_panes = HashMap::new();
        stored_panes.insert(
            "p1".to_string(),
            StoredPane {
                title: "shell".to_string(),
                local: false,
                cwd: None,
                program: None,
                args: Vec::new(),
                ssh: None,
            },
        );
        let mut stored = LayoutStore::default();
        stored.spaces.insert(
            workspace.id.clone(),
            StoredSpace {
                layout: stored_layout,
                panes: stored_panes,
            },
        );

        let mut spaces = HashMap::new();
        spaces.insert(
            workspace.id.clone(),
            SpaceRuntime {
                layout: Layout::new(),
                panes: HashMap::new(),
                editors: Vec::new(),
                active_editor: 0,
                nav: NavigationHistory::default(),
            },
        );

        let summaries = summaries_for(&workspaces, workspaces.active_id(), None, &spaces, &stored);
        assert_eq!(summaries.len(), 1);
        assert_eq!(
            summaries[0].total, 0,
            "the stashed live layout must win over the stored one"
        );
        assert_eq!(summaries[0].tone, theme::Tone::Muted);
    }

    #[test]
    fn a_live_layout_without_panes_is_empty() {
        let mut workspaces = WorkspaceSet::default();
        workspaces.add_remote("/srv/app").unwrap();
        let layout = Layout::new();
        let panes: HashMap<String, PaneRuntime> = HashMap::new();
        let summaries = summaries_for(
            &workspaces,
            workspaces.active_id(),
            Some((&layout, &panes)),
            &HashMap::new(),
            &LayoutStore::default(),
        );
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].total, 0);
        assert_eq!(summaries[0].attention, 0);
    }

    #[test]
    fn a_background_host_loads_its_own_state_subtree() {
        let dir = std::env::temp_dir().join(format!("cobdeck-host-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let identity = HostIdentity::new("root", "10.0.0.9", 2222);
        let global = dir.join("state.json");
        let state_path =
            storage::remote_state_path(&global, &identity.user, &identity.host, identity.port);
        std::fs::create_dir_all(state_path.parent().unwrap()).unwrap();
        let mut workspaces = WorkspaceSet::default();
        let workspace = workspaces.add_remote("/srv/app").unwrap();
        workspaces
            .save_merging(&state_path, &WorkspaceSet::default())
            .unwrap();
        let mut stored = LayoutStore::default();
        stored
            .spaces
            .insert(workspace.id.clone(), StoredSpace::default());
        save_layout_store(&state_path, &stored).unwrap();

        let state = HostState::load(&global, &identity);
        assert!(state.remote.is_none());
        assert_eq!(state.workspaces.workspaces().len(), 1);
        assert!(state.stored_layouts.spaces.contains_key(&workspace.id));
        assert_eq!(state.state_path, state_path);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
