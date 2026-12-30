//! Active and parked hosts, startup restoration, reconnect and handover.

use super::sidebar::SessionKey;
use super::{DeckApp, Space, default_local_root, session_tree, unix_now_secs};
use crate::connections::{SavedLogin, SavedLoginAuth};
use crate::file_ops::FileClipboard;
use crate::i18n::{tr, tr_args};
use crate::last_session::{HostIdentity, HostRef, LastSession};
use crate::layout_store::LayoutStore;
use crate::remote::RemoteWindow;
use crate::server_session::ServerSessionRegistry;
use crate::terminal_pane::TerminalPane;
use crate::{last_session, prefs};
use cob_secret::SecretString;
use cob_ssh::{ConnectionState, SshAuth, SshConfig};
use cob_workspace::WorkspaceSet;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::label::Label;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{TitleBar, WindowExt as _};
use gpui_kit::prelude::*;
use gpui_kit::*;
use gpui_kit::{WindowBounds, WindowOptions};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

/// A host menu action that must be confirmed before it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostAction {
    Detach,
    PopOut,
}

/// Only the selected SSH account reconnects at startup. The other hosts
/// are already registered and remain available even if authentication fails.
#[derive(Clone)]
pub(super) struct StartupRemote {
    pub(super) account: HostRef,
    pub(super) keep_local: bool,
}

impl HostIdentity {
    pub(super) fn from_remote(remote: &RemoteWindow) -> Self {
        Self::new(remote.user.clone(), remote.host.clone(), remote.port)
    }

    pub(super) fn label(&self) -> String {
        match self {
            Self::Local => tr("本地"),
            Self::Ssh(h) if h.port == 22 => format!("{}@{}", h.user, h.host),
            Self::Ssh(h) => format!("{}@{}:{}", h.user, h.host, h.port),
        }
    }
}

/// Connection lifecycle of one host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostConnection {
    Connected,
    /// At least one pooled transport still works, but another link is dead or
    /// unhealthy.
    Degraded,
    Disconnected,
    Connecting,
}

impl HostConnection {
    pub(super) fn is_connected(self) -> bool {
        matches!(self, Self::Connected | Self::Degraded)
    }
}

fn host_connection_from_state(state: ConnectionState) -> HostConnection {
    match state {
        ConnectionState::Healthy => HostConnection::Connected,
        ConnectionState::Degraded => HostConnection::Degraded,
        ConnectionState::Down => HostConnection::Disconnected,
    }
}

/// All runtime and persisted UI state scoped to one host. Active and parked
/// hosts share this representation so a switch cannot miss a new field.
#[derive(Default)]
pub(super) struct HostState {
    /// Files copied or cut in the FILES panel.
    pub(super) file_clipboard: Option<FileClipboard>,
    pub(super) tree: Option<session_tree::Tree>,
    /// `None` while the host is disconnected: its panes and control channel
    /// are dropped, while workspaces and layouts stay in memory and on disk.
    pub(super) remote: Option<RemoteWindow>,
    pub(super) workspaces: WorkspaceSet,
    pub(super) active_ws: String,
    pub(super) spaces: HashMap<String, Space>,
    pub(super) layouts: LayoutStore,
    /// UI metadata for the active host.
    pub(super) workspaces_path: PathBuf,
    pub(super) layouts_path: PathBuf,
    /// The workspace set as this window last loaded or wrote, used by
    /// `save_merging` so another window's edits survive.
    pub(super) workspaces_baseline: WorkspaceSet,
    /// Workspaces moved out of this window; they stay in the shared registry
    /// for the window that received them but are not listed here.
    pub(super) hidden_workspaces: HashSet<String>,
    /// Combined default-view order after a manual drag in the host-wide
    /// session list. Runtime-only, but follows the host across host switches.
    pub(super) session_manual_order: Vec<SessionKey>,
    /// Workspace ids whose saved layout this window deleted. Applied on the
    /// next layout write and then cleared.
    pub(super) removed_layouts: Vec<String>,
    /// Runtime-only server-session resume records for this host's panes.
    pub(super) server_sessions: ServerSessionRegistry,
}

impl HostState {
    pub(super) fn load_local() -> Self {
        let ui = prefs::state_dir().join("local-ui");
        let workspaces_path = ui.join("workspaces.json");
        let layouts_path = ui.join("layouts.json");
        let mut workspaces = WorkspaceSet::load(&workspaces_path)
            .or_else(|| WorkspaceSet::load_readonly(&prefs::workspaces_path()))
            .unwrap_or_default();
        if workspaces.is_empty() {
            workspaces.project_local(default_local_root());
        }
        workspaces.validate_active();
        // Only the sidebar and tool dock belong to the window. All tabs and
        // pane identities come from tree.attach, including on the first run.
        let mut layouts = if layouts_path.exists() {
            LayoutStore::load(&layouts_path)
        } else {
            LayoutStore::load(&prefs::layouts_path())
        };
        layouts.workspaces.clear();
        Self::from_disk(workspaces, layouts, workspaces_path, layouts_path)
    }

    /// Load a host that is not connected yet from its own state subtree.
    pub(super) fn load_ssh(identity: &HostRef) -> Self {
        let workspaces_path =
            prefs::remote_workspaces_path(&identity.user, &identity.host, identity.port);
        let layouts_path =
            prefs::remote_layouts_path(&identity.user, &identity.host, identity.port);
        let mut workspaces = WorkspaceSet::load_remote(&workspaces_path).unwrap_or_default();
        workspaces.validate_active();
        let layouts = LayoutStore::load(&layouts_path);
        Self::from_disk(workspaces, layouts, workspaces_path, layouts_path)
    }

    pub(super) fn from_disk(
        workspaces: WorkspaceSet,
        layouts: LayoutStore,
        workspaces_path: PathBuf,
        layouts_path: PathBuf,
    ) -> Self {
        let active_ws = workspaces.active_id().unwrap_or_default().to_string();
        Self {
            file_clipboard: None,
            tree: None,
            remote: None,
            workspaces_baseline: workspaces.clone(),
            workspaces,
            active_ws,
            spaces: HashMap::new(),
            layouts,
            workspaces_path,
            layouts_path,
            hidden_workspaces: HashSet::new(),
            session_manual_order: Vec::new(),
            removed_layouts: Vec::new(),
            server_sessions: ServerSessionRegistry::new(),
        }
    }

    /// Drop every live pane and the control channel, keeping the saved
    /// workspaces and layouts. Background work in flight is discarded by the
    /// host generation check.
    pub(super) fn kill_sessions(&mut self) {
        self.tree = None;
        self.spaces.clear();
        self.remote = None;
    }
}

/// A host in the window's registry while another host is active.
pub(super) struct HostSlot {
    pub(super) identity: HostIdentity,
    pub(super) connection: HostConnection,
    /// Last connection failure, shown in the row's tooltip until a retry.
    pub(super) error: Option<String>,
    /// Whether this window ever had live panes for the host. A never-connected
    /// row shows no workspace children.
    pub(super) ever_connected: bool,
    pub(super) state: HostState,
}

/// The deferred pane a user tried to activate while its host was offline.
#[derive(Clone)]
pub(super) struct PendingDeferredActivation {
    pub(super) host_id: String,
    pub(super) workspace_id: String,
    pub(super) tab_id: String,
    pub(super) pane_id: String,
}

impl DeckApp {
    pub(super) fn new_local_shell(
        window: &mut Window,
        cx: &mut Context<Self>,
        initialize: bool,
    ) -> Self {
        let mut app = Self::assemble(window, cx, HostState::load_local());
        app.local_host = Some(crate::local_server::LocalHost::for_app(cx));
        app.reconcile_marks(cx);
        if initialize {
            app.init_tool_dock(window, cx);
            let active = app.host.active_ws.clone();
            app.activate_workspace(&active, window, cx);
        }
        app
    }

    /// Start the local shell of a window that was waiting on a remote
    /// restore. Called once, after the restore fails or is cancelled.
    fn ensure_local_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tool_panels.is_empty() {
            return;
        }
        self.reconcile_marks(cx);
        self.init_tool_dock(window, cx);
        let active = self.host.active_ws.clone();
        self.activate_workspace(&active, window, cx);
    }

    // -- hosts -----------------------------------------------------------

    pub(super) fn active_host_id(&self) -> Option<String> {
        self.active_host.as_ref().map(HostIdentity::id)
    }

    pub(super) fn host_identity(&self, host_id: &str) -> Option<HostIdentity> {
        if self.active_host_id().as_deref() == Some(host_id) {
            return self.active_host.clone();
        }
        self.hosts.get(host_id).map(|slot| slot.identity.clone())
    }

    pub(super) fn host_connection(&self, host_id: &str) -> Option<HostConnection> {
        if host_id == "local" {
            return Some(if self.local_connecting {
                HostConnection::Connecting
            } else if self
                .local_client
                .as_ref()
                .is_none_or(|client| client.is_closed())
            {
                HostConnection::Disconnected
            } else {
                HostConnection::Connected
            });
        }
        if self.host_reconnecting.contains(host_id) {
            return Some(HostConnection::Connecting);
        }
        if self.active_host_id().as_deref() == Some(host_id) {
            return Some(match self.host.remote.as_ref() {
                Some(remote) => host_connection_from_state(remote.control.connection_state_now()),
                None => HostConnection::Disconnected,
            });
        }
        self.hosts.get(host_id).map(|slot| {
            if slot.connection.is_connected() {
                // A silently dead or degraded control behind a background
                // host must be reported from the actual pool state.
                match slot.state.remote.as_ref() {
                    Some(remote) => {
                        host_connection_from_state(remote.control.connection_state_now())
                    }
                    None => HostConnection::Disconnected,
                }
            } else {
                slot.connection
            }
        })
    }

    /// Whether the active remote host's transport pool still has a live link.
    pub(super) fn remote_connected(&self) -> bool {
        self.host
            .remote
            .as_ref()
            .is_some_and(|remote| remote.control.is_connected_now())
    }

    fn clear_pending_deferred_for_host(&mut self, host_id: &str) {
        if self
            .pending_deferred_activation
            .as_ref()
            .is_some_and(|pending| pending.host_id == host_id)
        {
            self.pending_deferred_activation = None;
        }
    }

    /// Reset remote panes that were waiting for a host reconnect after that
    /// reconnect failed or was cancelled, so their retry UI returns.
    /// Only panes of `host_id` are touched: another host's pane may be
    /// mid-connect and must keep its pending result.
    pub(super) fn abort_remote_reconnect_waiters(
        &mut self,
        host_id: &str,
        message: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let mut terminals: Vec<Entity<TerminalPane>> = Vec::new();
        for space in self.host.spaces.values().chain(
            self.hosts
                .values()
                .flat_map(|slot| slot.state.spaces.values()),
        ) {
            for pane in space.panes.values() {
                if let Some(terminal) = pane.terminal() {
                    terminals.push(terminal.clone());
                }
            }
        }
        terminals.retain(|terminal| {
            terminal
                .read(cx)
                .remote_endpoint()
                .is_some_and(|(user, host, port)| {
                    HostIdentity::new(user, host, port).id() == host_id
                })
        });
        let message: Option<SharedString> = message.map(Into::into);
        for terminal in terminals {
            terminal.update(cx, |pane, cx| {
                pane.reconnect_aborted(message.clone(), cx);
            });
        }
    }

    pub(super) fn host_is_connected(&self, host_id: &str) -> bool {
        self.host_connection(host_id)
            .is_some_and(HostConnection::is_connected)
    }

    /// Switch the window's active host. The outgoing host keeps its sessions
    /// running in `hosts`; only its frames stop until it is shown again.
    pub(super) fn switch_host(
        &mut self,
        host_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.install_host(host_id, window, cx) {
            return;
        }
        let active = self.host.active_ws.clone();
        self.activate_workspace(&active, window, cx);
        if let Some(workspace) = self.host.workspaces.get(&active).cloned()
            && (!self.is_remote() || self.remote_connected())
        {
            self.remember_recent_workspace(&workspace);
        }
    }

    /// A direct workspace jump must not also open the host's previous folder.
    pub(super) fn install_host(
        &mut self,
        host_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active_host_id().as_deref() == Some(host_id) || !self.hosts.contains_key(host_id) {
            return false;
        }
        if self
            .pending_deferred_activation
            .as_ref()
            .is_some_and(|pending| pending.host_id != host_id)
        {
            self.pending_deferred_activation = None;
        }
        // The watcher belongs to the installed host. Drop it before moving
        // that host's state into the background so no old path tree can keep
        // receiving events while the target host is installed.
        self.stop_file_updates();
        // Results that belong to the host being left must not land in the
        // next host's flat state, even when both use `w1` ids.
        self.host_generation = self.host_generation.wrapping_add(1);
        self.git_generation = self.git_generation.wrapping_add(1);
        self.cancel_search();
        if self.active_host.is_some() && self.startup_remote.is_none() {
            if self.touch_active_workspace() || self.workspace_save_pending {
                self.save_workspaces();
            }
            self.persist_layouts(cx);
        }
        // Background hosts keep their sessions alive but stop painting; the
        // next `sync_pane_visibility` only sees the host that is installed.
        for space in self.host.spaces.values() {
            for pane in space.panes.values() {
                if let Some(terminal) = pane.terminal() {
                    terminal.update(cx, |pane, cx| pane.set_visible(false, cx));
                }
            }
        }
        let was_connected = !self.is_remote() || self.remote_connected();
        if let Some(identity) = self.active_host.take() {
            let mut state = std::mem::take(&mut self.host);
            // A Server handshake still in flight is dropped by the generation
            // check; clear its flag so switching back retries immediately.
            for space in state.spaces.values_mut() {
                space.backend_connecting = false;
                // The commit itself continues on the old host; its result is
                // dropped, so the panel must not stay disabled forever.
                space.git_committing = false;
                space.git_operation = None;
            }
            let error = self.active_host_error.take();
            self.hosts.insert(
                identity.id(),
                HostSlot {
                    identity,
                    connection: if was_connected {
                        HostConnection::Connected
                    } else {
                        HostConnection::Disconnected
                    },
                    error,
                    ever_connected: true,
                    state,
                },
            );
        }
        let Some(mut target) = self.hosts.remove(host_id) else {
            return false;
        };
        self.active_host = Some(target.identity.clone());
        self.active_host_error = target.error.take();
        self.host = target.state;
        // The host's panes were hidden while the theme may have changed; give
        // them the current palette and font size before they paint again.
        self.apply_prefs(cx);
        self.resume_tree(window, cx);
        self.refresh_tool_panels(cx);
        self.sync_pane_visibility(cx);
        self.reconcile_marks(cx);
        self.record_last_session();
        cx.notify();
        true
    }

    /// Fold or unfold every workspace and group row under one host in the
    /// multi-host sidebar. Only the sidebar list changes; sessions keep
    /// running, and the flag is not persisted across launches.
    pub(super) fn toggle_host_collapsed(&mut self, host_id: &str, cx: &mut Context<Self>) {
        if !self.host_order.iter().any(|id| id == host_id) {
            return;
        }
        if !self.collapsed_hosts.remove(host_id) {
            self.collapsed_hosts.insert(host_id.to_string());
        }
        cx.notify();
    }

    /// Open a host row: switch when it has a live connection, otherwise ask
    /// for the password again and reconnect into this window.
    pub(super) fn open_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.host_reconnecting.contains(host_id) {
            return;
        }
        if self.host_is_connected(host_id) {
            self.switch_host(host_id, window, cx);
            return;
        }
        let Some(identity) = self.host_identity(host_id) else {
            return;
        };
        if !self.hosts.contains_key(host_id) && self.active_host_id().as_deref() != Some(host_id) {
            return;
        }
        if self.active_host_id().as_deref() != Some(host_id) {
            self.switch_host(host_id, window, cx);
        }
        let HostIdentity::Ssh(identity) = identity else {
            self.connect_local_server(&self.host.active_ws.clone(), window, cx);
            return;
        };
        let saved = crate::connections::saved_login(&identity.user, &identity.host, identity.port);
        let saved_error = match saved {
            Ok(Some(saved)) => {
                let mut config = Self::config_for_saved_login(&identity.host, identity.port, saved);
                config.resolve_alias();
                self.start_saved_host_reconnect(identity.clone(), config, window, cx);
                return;
            }
            Err(error) => Some(tr_args(
                "无法读取已保存的凭据：{error}",
                &[("error", error.to_string())],
            )),
            Ok(None) => None,
        };
        let error = saved_error
            .or_else(|| self.hosts.get(host_id).and_then(|slot| slot.error.clone()))
            .or_else(|| self.active_host_error.clone())
            .unwrap_or_else(|| tr("主机已断开，没有可用的已保存凭据").to_string());
        self.fill_ssh_account(
            &identity.user,
            &identity.host,
            identity.port,
            Some(error),
            window,
            cx,
        );
    }

    pub(super) fn start_saved_host_reconnect(
        &mut self,
        identity: HostRef,
        config: SshConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_id = HostIdentity::Ssh(identity.clone()).id();
        if !self.host_reconnecting.insert(host_id.clone()) {
            return;
        }
        let generation = self.host_generation;
        let (tx, rx) = async_channel::bounded(1);
        #[cfg(test)]
        let fixture_home = self.transport_fixture_home.clone();
        crate::runtime::runtime().spawn(async move {
            let _ = tx
                .send(
                    crate::remote::connect(
                        config,
                        #[cfg(test)]
                        fixture_home,
                    )
                    .await,
                )
                .await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = match rx.recv().await {
                Ok(result) => result,
                Err(_) => {
                    let _ = this.update_in(cx, |this, _, cx| {
                        this.host_reconnecting.remove(&host_id);
                        this.clear_pending_deferred_for_host(&host_id);
                        this.abort_remote_reconnect_waiters(
                            &host_id,
                            Some(tr("SSH 连接已断开").to_string()),
                            cx,
                        );
                        cx.notify();
                    });
                    return;
                }
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.host_reconnecting.remove(&host_id);
                if this.host_generation != generation || this.host_identity(&host_id).is_none() {
                    return;
                }
                match result {
                    Ok(start) => {
                        if let Err(error) = this.join_host(start, window, cx) {
                            this.abort_remote_reconnect_waiters(&host_id, Some(error.clone()), cx);
                            this.fill_ssh_account(
                                &identity.user,
                                &identity.host,
                                identity.port,
                                Some(error),
                                window,
                                cx,
                            );
                        }
                    }
                    Err(error) => {
                        this.abort_remote_reconnect_waiters(&host_id, Some(error.clone()), cx);
                        this.fill_ssh_account(
                            &identity.user,
                            &identity.host,
                            identity.port,
                            Some(error),
                            window,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// A workspace row under a host: switch hosts when needed and open it.
    pub(super) fn open_workspace_on_host(
        &mut self,
        host_id: &str,
        workspace_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .workspaces_on_host(Some(host_id))
            .is_some_and(|set| set.get(workspace_id).is_some())
        {
            return;
        }
        self.install_host(host_id, window, cx);
        if self.is_remote() && !self.remote_connected() {
            self.host.workspaces.activate(workspace_id);
            self.host.active_ws = workspace_id.to_owned();
            self.open_host(host_id, window, cx);
        } else {
            if self.host.active_ws == workspace_id
                && let Some(workspace) = self.host.workspaces.get(workspace_id).cloned()
            {
                self.remember_recent_workspace(&workspace);
            }
            self.activate_workspace(workspace_id, window, cx);
        }
        self.request_tree_workspace(workspace_id);
    }

    /// Make room for a host that has no workspace yet and return the id of the
    /// workspace to open.
    fn ensure_host_workspace(&mut self, home: &str) -> Option<String> {
        if let Some(id) = self.host.workspaces.active_id().map(str::to_string) {
            return Some(id);
        }
        if let Some(first) = self.host.workspaces.workspaces().first() {
            let id = first.id.clone();
            self.host.workspaces.activate(&id);
            return Some(id);
        }
        match self.host.workspaces.add_remote(home.to_string()) {
            Ok(workspace) => {
                let id = workspace.id.clone();
                self.save_workspaces();
                Some(id)
            }
            Err(error) => {
                log::warn!("1.0 remote: cannot add the login directory: {error}");
                None
            }
        }
    }

    /// Adopt a connection into this window: reconnect the active host, or
    /// register/refresh another host and switch to it.
    pub(super) fn join_host(
        &mut self,
        start: crate::remote::RemoteStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let remote = RemoteWindow::from(start);
        let home = remote.home.clone();
        self.install_remote(remote, window, cx);
        let active = self
            .ensure_host_workspace(&home)
            .ok_or_else(|| tr("无法打开远程工作区"))?;
        if self.host.active_ws == active
            && let Some(workspace) = self.host.workspaces.get(&active).cloned()
        {
            self.remember_recent_workspace(&workspace);
        }
        self.activate_workspace(&active, window, cx);
        self.request_tree_workspace(&active);
        self.finish_pending_deferred_activation(window, cx);
        self.record_last_session();
        Ok(())
    }

    /// A reconnect can rebuild clean workspaces from the session tree. Keep
    /// unsaved buffers alive until the deferred snapshot can be applied and
    /// detach their terminals from the dead transport.
    pub(super) fn prepare_ssh_reconnect(
        spaces: &mut HashMap<String, Space>,
        layouts: &LayoutStore,
        cx: &App,
    ) {
        spaces.retain(|id, space| {
            if !space.panes.values().any(|pane| pane.is_dirty(cx)) {
                return false;
            }
            space.backend = None;
            space.backend_connecting = false;
            space.remote_backend_error = None;
            if let Some(saved) = layouts.workspaces.get(id) {
                space.panes.retain(|pane_id, item| {
                    if item.terminal().is_some()
                        && let Some(record) = saved.panes.get(pane_id)
                    {
                        space
                            .deferred_remote_terminals
                            .insert(pane_id.clone(), record.clone());
                        return false;
                    }
                    true
                });
            }
            true
        });
    }

    pub(super) fn install_remote(
        &mut self,
        remote: RemoteWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let identity = HostIdentity::from_remote(&remote);
        let host_id = identity.id();
        self.collapsed_hosts.remove(&host_id);
        if self.host_is_connected(&host_id) {
            self.install_host(&host_id, window, cx);
            if let Some(current) = &mut self.host.remote
                && current.client.as_ref().is_none_or(|c| c.is_closed())
                && Arc::ptr_eq(&current.server_connect, &remote.server_connect)
            {
                current.client = remote.client;
            }
            return;
        }
        self.capture_server_session_states(cx);
        if self.active_host_id().as_deref() == Some(host_id.as_str()) {
            let previous_dead = self
                .host
                .remote
                .as_ref()
                .is_some_and(|remote| !remote.control.is_connected_now());
            self.host.remote = Some(remote);
            self.active_host_error = None;
            if previous_dead {
                // The old control died silently. Persist the layouts and
                // rebuild the spaces with the new control so every terminal
                // returns to a deferred placeholder instead of staying bound
                // to the dead pool.
                if self.touch_active_workspace() {
                    self.save_workspaces();
                }
                self.persist_layouts(cx);
                self.cancel_search();
                Self::prepare_ssh_reconnect(&mut self.host.spaces, &self.host.layouts, cx);
                self.host.tree = None;
                // Drop cached Docks so they cannot pin stale terminal views.
                self.drop_host_pane_docks(&host_id);
                self.host_generation = self.host_generation.wrapping_add(1);
                self.git_generation = self.git_generation.wrapping_add(1);
            }
            return;
        }
        let mut slot = match self.hosts.remove(&host_id) {
            Some(slot) => slot,
            None => HostSlot {
                identity: identity.clone(),
                connection: HostConnection::Connecting,
                error: None,
                ever_connected: false,
                state: HostState::load_ssh(identity.ssh().expect("SSH connection")),
            },
        };
        let previous_dead = slot
            .state
            .remote
            .as_ref()
            .is_some_and(|remote| !remote.control.is_connected_now());
        if previous_dead {
            let now = unix_now_secs();
            if !slot.state.active_ws.is_empty() {
                slot.state
                    .workspaces
                    .touch_opened(&slot.state.active_ws, now);
            }
            Self::prepare_ssh_reconnect(&mut slot.state.spaces, &slot.state.layouts, cx);
            slot.state.tree = None;
            // Drop the background host's cached Docks before rebuilding its
            // spaces against the new control.
            self.drop_host_pane_docks(&host_id);
        }
        slot.state.remote = Some(remote);
        slot.connection = HostConnection::Connected;
        slot.error = None;
        slot.ever_connected = true;
        if !self.host_order.contains(&host_id) {
            self.host_order.push(host_id.clone());
        }
        self.hosts.insert(host_id.clone(), slot);
        self.install_host(&host_id, window, cx);
    }

    /// Activate the deferred pane that waited for a host reconnect.
    fn finish_pending_deferred_activation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_deferred_activation.clone() else {
            return;
        };
        if self.active_host_id().as_deref() != Some(pending.host_id.as_str()) {
            return;
        }
        if !self.remote_connected() {
            return;
        }
        if !self.host.spaces.contains_key(&pending.workspace_id) {
            if self.host.workspaces.get(&pending.workspace_id).is_none() {
                self.pending_deferred_activation = None;
                return;
            }
            self.activate_workspace(&pending.workspace_id, window, cx);
        }
        let pending_deferred = self
            .host
            .spaces
            .get(&pending.workspace_id)
            .is_some_and(|space| {
                space
                    .deferred_remote_terminals
                    .contains_key(&pending.pane_id)
            });
        self.pending_deferred_activation = None;
        if !pending_deferred {
            return;
        }
        if self.host.active_ws != pending.workspace_id {
            self.activate_workspace(&pending.workspace_id, window, cx);
        }
        self.activate_pane(&pending.tab_id, &pending.pane_id, window, cx);
    }

    /// Remember a deferred pane whose host is down and start the real host
    /// reconnect path (saved credentials or the SSH form).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn request_deferred_activation(
        &mut self,
        host_id: String,
        workspace_id: String,
        tab_id: &str,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_host_id().as_deref() != Some(host_id.as_str()) {
            return;
        }
        self.pending_deferred_activation = Some(PendingDeferredActivation {
            host_id: host_id.clone(),
            workspace_id,
            tab_id: tab_id.to_string(),
            pane_id: pane_id.to_string(),
        });
        self.open_host(&host_id, window, cx);
    }

    /// Detach projections without closing server sessions or deleting layouts.
    fn detach_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if host_id == "local" || self.host_identity(host_id).is_none() {
            return;
        }
        if self.host_has_dirty_editors(host_id, cx) {
            window.push_notification(
                Notification::error(tr("断开该主机前，请先保存或关闭其中未保存的文件")),
                cx,
            );
            return;
        }
        self.clear_pending_deferred_for_host(host_id);
        self.host_generation = self.host_generation.wrapping_add(1);
        self.git_generation = self.git_generation.wrapping_add(1);
        let is_active = self.active_host_id().as_deref() == Some(host_id);
        if is_active {
            self.cancel_search();
            self.stop_file_updates();
            self.persist_layouts(cx);
            for space in self.host.spaces.values() {
                for pane in space.panes.values() {
                    if let Some(terminal) = pane.terminal() {
                        terminal.update(cx, |pane, cx| pane.kill(cx));
                    }
                }
            }
            self.host.spaces.clear();
            self.host.tree = None;
            self.host.remote = None;
            self.active_host_error = None;
            if self.workspace_save_pending {
                self.save_workspaces();
            }
            drop(std::mem::take(&mut self.host));
            self.active_host = None;
        } else if let Some(slot) = self.hosts.get_mut(host_id) {
            for space in slot.state.spaces.values() {
                for pane in space.panes.values() {
                    if let Some(terminal) = pane.terminal() {
                        terminal.update(cx, |pane, cx| pane.kill(cx));
                    }
                }
            }
        }
        self.finish_host_removal(host_id, is_active, window, cx);
    }

    /// Unsaved buffers that belong to one host only; a dirty buffer on another
    /// host must not block this one.
    fn host_has_dirty_editors(&self, host_id: &str, cx: &App) -> bool {
        if self.active_host_id().as_deref() == Some(host_id) {
            return self
                .host
                .spaces
                .values()
                .any(|space| space.panes.values().any(|pane| pane.is_dirty(cx)));
        }
        self.hosts.get(host_id).is_some_and(|slot| {
            slot.state
                .spaces
                .values()
                .any(|space| space.panes.values().any(|pane| pane.is_dirty(cx)))
        })
    }

    fn finish_host_removal(
        &mut self,
        host_id: &str,
        is_active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_host_pane_docks(host_id);
        self.host_order.retain(|id| id != host_id);
        self.collapsed_hosts.remove(host_id);
        self.hosts.remove(host_id);
        if is_active {
            match self.host_order.first().cloned() {
                Some(next) => self.switch_host(&next, window, cx),
                None => {
                    // No active host remains for record_last_session.
                    if !self.last_session_path.as_os_str().is_empty() {
                        last_session::save(&self.last_session_path, &LastSession::Local);
                    }
                    window.remove_window();
                    return;
                }
            }
        }
        self.reconcile_marks(cx);
        self.record_last_session();
        cx.notify();
    }

    /// Move a whole host to a new window without reconnecting. Live sessions,
    /// terminal views and editor buffers are handed over as-is.
    fn pop_out_host(&mut self, host_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.host_has_dirty_editors(host_id, cx) {
            window.push_notification(
                Notification::error(tr("移动该主机前，请先保存或关闭其中未保存的文件")),
                cx,
            );
            return;
        }
        self.clear_pending_deferred_for_host(host_id);
        let is_active = self.active_host_id().as_deref() == Some(host_id);
        if is_active {
            self.cancel_search();
            self.persist_layouts(cx);
            if self.workspace_save_pending {
                self.save_workspaces();
            }
        }
        let Some(identity) = self.host_identity(host_id) else {
            return;
        };
        let state = if is_active {
            Some(std::mem::take(&mut self.host))
        } else {
            self.hosts.remove(host_id).map(|slot| slot.state)
        };
        let Some(state) = state else {
            return;
        };
        if is_active {
            // The identity travels with the state to the new window; leaving
            // it here would make `switch_host` stash an empty old host.
            self.active_host = None;
            self.active_host_error = None;
        }
        self.drop_host_pane_docks(host_id);
        self.host_order.retain(|id| id != host_id);
        let was_collapsed = self.collapsed_hosts.remove(host_id);
        self.hosts.remove(host_id);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(
                    px(prefs::DEFAULT_WINDOW_SIZE.0),
                    px(prefs::DEFAULT_WINDOW_SIZE.1),
                ),
                cx,
            ))),
            window_min_size: Some(size(
                px(prefs::MIN_WINDOW_SIZE.0),
                px(prefs::MIN_WINDOW_SIZE.1),
            )),
            ..TitleBar::window_options()
        };
        let moved_identity = identity.clone();
        // `open_window` drops its constructor closure when it fails, so keep
        // the host in a shared slot until the window really exists.
        let handover = Rc::new(RefCell::new(Some(state)));
        let handover_for_window = handover.clone();
        // `gpui_kit::open_window` installs the Base `Root` (and the component
        // `WindowState` plugin). A raw `cx.open_window` would leave dialogs and
        // `has_active_dialog` without their window state and panic on the first
        // dirty-editor close.
        let created = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| {
                let state = handover_for_window
                    .borrow_mut()
                    .take()
                    .expect("host state is handed over once");
                DeckApp::new_host_handover(window, cx, moved_identity, state)
            })
        });
        let host_id = host_id.to_string();
        cx.spawn_in(window, async move |this, cx| match created.await {
            Ok((handle, _)) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                    if is_active {
                        match this.host_order.first().cloned() {
                            Some(next) => this.switch_host(&next, window, cx),
                            None => {
                                this.record_last_session();
                                window.remove_window();
                                return;
                            }
                        }
                    }
                    this.reconcile_marks(cx);
                    this.record_last_session();
                    cx.notify();
                });
            }
            Err(error) => {
                log::warn!("1.0 remote: host handover failed: {error}");
                let _ = this.update_in(cx, move |this, window, cx| {
                    if let Some(state) = handover.borrow_mut().take() {
                        if was_collapsed {
                            this.collapsed_hosts.insert(host_id);
                        }
                        let connected = state
                            .remote
                            .as_ref()
                            .is_some_and(|remote| remote.control.is_connected_now());
                        if is_active {
                            let id = identity.id();
                            if !this.host_order.contains(&id) {
                                this.host_order.insert(0, id);
                            }
                            this.active_host = Some(identity);
                            this.host = state;
                            let active = this.host.active_ws.clone();
                            this.activate_workspace(&active, window, cx);
                        } else {
                            let id = identity.id();
                            if !this.host_order.contains(&id) {
                                this.host_order.push(id.clone());
                            }
                            this.hosts.insert(
                                id,
                                HostSlot {
                                    identity,
                                    connection: if connected {
                                        HostConnection::Connected
                                    } else {
                                        HostConnection::Disconnected
                                    },
                                    error: None,
                                    ever_connected: true,
                                    state,
                                },
                            );
                        }
                    }
                    window.push_notification(
                        Notification::error(tr("无法打开新窗口，主机保留在当前窗口")),
                        cx,
                    );
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Ask before a destructive host action. The action is deferred because it
    /// replaces the active host's state while the dialog is still mounted.
    pub(super) fn confirm_host_action(
        &mut self,
        action: HostAction,
        host_id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let (title, body, confirm) = match action {
            HostAction::Detach => (
                tr("断开连接"),
                tr_args(
                    "断开「{name}」并从侧栏移除？远端会话将继续运行。",
                    &[("name", name.clone())],
                ),
                tr("断开连接"),
            ),
            HostAction::PopOut => (
                tr("移动到新窗口"),
                tr_args(
                    "把「{name}」及其终端、编辑器移动到新窗口？",
                    &[("name", name.clone())],
                ),
                tr("移动"),
            ),
        };
        let weak = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let weak = weak.clone();
            let host_id = host_id.clone();
            dialog
                .title(title.clone())
                .w(px(480.0))
                .child(Label::new(body.clone()).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-host-action-cancel")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("v1-host-action-confirm")
                                .danger()
                                .label(confirm.clone())
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let weak = weak.clone();
                                    let host_id = host_id.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = weak.update(cx, |this, cx| match action {
                                            HostAction::Detach => {
                                                this.detach_host(&host_id, window, cx)
                                            }
                                            HostAction::PopOut => {
                                                this.pop_out_host(&host_id, window, cx)
                                            }
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    /// Move a host and its live panes to another window. Rebind the session
    /// tree there since its event handlers belong to the original window.
    fn new_host_handover(
        window: &mut Window,
        cx: &mut Context<Self>,
        identity: HostIdentity,
        mut state: HostState,
    ) -> Self {
        // The old window owns the subscription. As before, start the new
        // window's merge baseline at the workspace set it received.
        state.tree = None;
        state.workspaces_baseline = state.workspaces.clone();
        let active_ws = state.active_ws.clone();
        let mut app = Self::assemble(window, cx, state);
        if identity == HostIdentity::Local {
            app.local_host = Some(crate::local_server::LocalHost::for_app(cx));
        }
        app.active_host = Some(identity.clone());
        app.host_order = vec![identity.id()];
        for (id, space) in app.host.spaces.iter_mut() {
            Self::resubscribe_space(space, id, window, cx);
        }
        app.reconcile_marks(cx);
        app.init_tool_dock(window, cx);
        app.activate_workspace(&active_ws, window, cx);
        app.refresh_tool_panels(cx);
        app.sync_pane_visibility(cx);
        app.focus_active_tab(window, cx);
        app.record_last_session();
        app
    }

    pub(super) fn is_remote(&self) -> bool {
        matches!(self.active_host, Some(HostIdentity::Ssh(_)))
    }

    pub(super) fn config_for_saved_login(host: &str, port: u16, saved: SavedLogin) -> SshConfig {
        SshConfig {
            host: host.to_string(),
            port,
            user: saved.user,
            auth: match saved.auth {
                SavedLoginAuth::Password(password) => {
                    SshAuth::Password(SecretString::new(password))
                }
                SavedLoginAuth::Key { path, passphrase } => SshAuth::Key {
                    path,
                    passphrase: passphrase.map(SecretString::new),
                },
                SavedLoginAuth::OneKey { password, .. } => {
                    SshAuth::Password(SecretString::new(password))
                }
            },
            cols: crate::remote::DEFAULT_COLS,
            rows: crate::remote::DEFAULT_ROWS,
            scrollback: crate::remote::SCROLLBACK,
            accept_unknown_host_key: saved.accept_unknown_host_key,
            known_hosts_path: None,
            known_hosts_fallback_path: Some(prefs::known_hosts_fallback()),
            inactivity_timeout: None,
            max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
            idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
        }
    }

    // -- workspaces ------------------------------------------------------

    pub(super) fn record_last_session(&self) {
        if self.startup_remote.is_some() || self.last_session_path.as_os_str().is_empty() {
            return;
        }
        let Some(active) = self.active_host.clone() else {
            return;
        };
        let hosts = self
            .host_order
            .iter()
            .filter_map(|id| self.host_identity(id))
            .collect();
        last_session::save(
            &self.last_session_path,
            &LastSession::Window { active, hosts },
        );
    }

    /// Reconnect in the existing shell without opening another OS window.
    pub(super) fn start_remote_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(startup) = self.startup_remote.clone() else {
            return;
        };
        let saved = match crate::connections::saved_login(
            &startup.account.user,
            &startup.account.host,
            startup.account.port,
        ) {
            Ok(Some(saved)) => saved,
            Ok(None) => {
                self.finish_remote_restore_failure(
                    tr("没有此主机的已保存会话。请输入密码后重新连接。"),
                    window,
                    cx,
                );
                return;
            }
            Err(error) => {
                self.finish_remote_restore_failure(
                    tr_args(
                        "无法读取已保存的凭据：{error}",
                        &[("error", error.to_string())],
                    ),
                    window,
                    cx,
                );
                return;
            }
        };
        let mut config =
            Self::config_for_saved_login(&startup.account.host, startup.account.port, saved);
        config.resolve_alias();
        self.startup_generation = self.startup_generation.wrapping_add(1);
        let generation = self.startup_generation;
        let (tx, rx) = async_channel::bounded(1);
        #[cfg(test)]
        let fixture_home = self.transport_fixture_home.clone();
        crate::runtime::runtime().spawn(async move {
            let _ = tx
                .send(
                    crate::remote::connect(
                        config,
                        #[cfg(test)]
                        fixture_home,
                    )
                    .await,
                )
                .await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            match result {
                Ok(start) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.startup_generation != generation || this.startup_remote.is_none() {
                            return;
                        }
                        this.init_tool_dock(window, cx);
                        if let Err(error) = this.join_host(start, window, cx) {
                            this.finish_remote_restore_failure(error, window, cx);
                            return;
                        }
                        if !startup.keep_local {
                            this.hosts.remove("local");
                            this.host_order.retain(|id| id != "local");
                        }
                        this.startup_remote = None;
                        this.record_last_session();
                        cx.notify();
                    });
                }
                Err(error) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.startup_generation == generation && this.startup_remote.is_some() {
                            this.finish_remote_restore_failure(&error, window, cx);
                        }
                    });
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Keep the local workspaces available after a failed automatic reconnect,
    /// with the SSH form prefilled and focused on the password field.
    fn finish_remote_restore_failure(
        &mut self,
        error: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(startup) = self.startup_remote.take() else {
            return;
        };
        self.startup_generation = self.startup_generation.wrapping_add(1);
        self.ensure_local_shell(window, cx);
        self.record_last_session();
        self.fill_ssh_account(
            &startup.account.user,
            &startup.account.host,
            startup.account.port,
            Some(error.into()),
            window,
            cx,
        );
    }

    /// Keep using local workspaces when the user declines the automatic remote
    /// restore. The in-flight connection is discarded by its generation.
    pub(super) fn cancel_remote_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.startup_remote.take().is_none() {
            return;
        }
        self.startup_generation = self.startup_generation.wrapping_add(1);
        self.ensure_local_shell(window, cx);
        self.record_last_session();
        window.push_notification(Notification::info(tr("已取消恢复 SSH 工作区")), cx);
        cx.notify();
    }
}
