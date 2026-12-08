//! Remote windows: one SSH host per window, remote workspaces and the remote
//! folder picker.
//!
//! A remote window never holds local panes. Each tab opens its own SSH
//! connection (the same credentials as the window) so the process probe keeps
//! attributing agents per pane instead of seeing every shell on the host.
//!
//! Child module of `app`. Methods still take `CobDeckApp`; they share the state
//! defined in the parent module.

use super::*;

use cob_connections::{RecentEntry, SavedSession};
use cob_remote::{canonical_remote_dir, list_remote_dirs};
use gpui::{TitlebarOptions, WindowBounds, WindowOptions, size};

/// Where a newly connected remote pane should be inserted. The target is
/// captured before the async connection so a user switching workspaces while
/// the connection opens still gets the pane in the right place.
enum RemoteInsert {
    Tab {
        name: Option<String>,
    },
    Split {
        tab_id: String,
        /// Id reserved for the half that is still connecting. The split node
        /// is in the layout already; this becomes its `PaneRuntime` key.
        new_pane_id: String,
    },
    /// Fill a pane that a restored stored layout reserved. The layout already
    /// has the tab/split; this only supplies the authenticated session.
    Restore {
        pane_id: String,
        tab_id: String,
        /// Stored pane label; an empty value keeps the generated shell title.
        title: String,
        /// The stored active pane may take keyboard focus when it lands.
        focus: bool,
    },
}

/// One leaf read out of a stored space, before the restore plan decides
/// whether it receives the existing session.
struct StoredRemoteLeaf {
    tab_id: String,
    pane_id: String,
    title: String,
    start_dir: Option<String>,
}

/// One leaf of a stored remote layout that still needs a connection.
struct RestoredRemoteLeaf {
    tab_id: String,
    pane_id: String,
    title: String,
    start_dir: Option<String>,
    focus: bool,
}

/// A stored remote layout prepared for installation. The session that opened
/// the window (when there is one) already fills its pane; `leaves` is the set
/// of panes that still need a fresh SSH connection.
struct RestoredRemotePlan {
    layout: Layout,
    panes: HashMap<String, PaneRuntime>,
    leaves: Vec<RestoredRemoteLeaf>,
    focus_pane: Option<String>,
}

/// Probe the login shell on the far side. `$SHELL` is the shell the SSH server
/// starts for the PTY, so it names what the pane header should display. The
/// command uses only POSIX/fish-compatible syntax; a missing or odd value
/// falls back to `sh`.
pub(super) async fn probe_remote_shell(control: &SshControl) -> String {
    let output = control
        .exec("printf '%s\\n' \"$SHELL\"", Duration::from_secs(6), 4096)
        .await;
    let Ok(output) = output else {
        return "sh".to_string();
    };
    let path = output.stdout_text();
    let path = path.lines().map(str::trim).find(|line| !line.is_empty());
    let Some(path) = path else {
        return "sh".to_string();
    };
    shell_basename(path)
}

/// Read the source pane's live directory for a split or quick-open.
///
/// The probe makes two exec round trips (process tree, then cwd), and its
/// individual steps are already bounded. The outer deadline is deliberately
/// larger than either one: the old one-second split timeout frequently expired
/// before the second round trip and silently made the new pane start at the
/// workspace root.
pub(super) async fn probe_remote_shell_cwd(control: &SshControl) -> Option<String> {
    tokio::time::timeout(
        Duration::from_secs(8),
        control.probe_shell_cwd(Duration::from_secs(4), 512 * 1024),
    )
    .await
    .ok()
    .flatten()
}

/// Whether a new authenticated connection should join the window it was made
/// from. A local window never merges (local and SSH panes are never mixed); a
/// remote window merges when the setting asks for it, or when the host is
/// already one of its rows (a sidebar reconnect must not open a third window).
pub(super) fn joins_current_remote_window(
    is_remote_window: bool,
    multi_host_window: bool,
    host_is_registered: bool,
) -> bool {
    is_remote_window && (multi_host_window || host_is_registered)
}

/// `bash` from `/bin/bash`, `fish` from `/usr/bin/fish`, `sh` from a missing
/// or unhelpful value. Login shells are sometimes reported as `-bash`.
fn shell_basename(path: &str) -> String {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim_start_matches('-');
    if name.is_empty() {
        "sh".to_string()
    } else {
        name.to_string()
    }
}

impl CobDeckApp {
    /// A remote window stays remote while its host is disconnected: `remote`
    /// is then `None`, but the local shell/file rules must not take over.
    pub(super) fn is_remote(&self) -> bool {
        self.remote_window
    }

    /// Remember which mode this window had, so the next launch can reopen the
    /// remote host instead of falling back to a local window.
    pub(super) fn record_last_session(&self) {
        // A remote window between hosts (one was popped out, another is being
        // installed) must not overwrite the moved window's record with
        // `Local`.
        if self.remote_window && self.active_host.is_none() {
            return;
        }
        let session = match &self.active_host {
            Some(active) => {
                // The other hosts are registered as disconnected rows on the
                // next launch; only the active one is reconnected. Keeping the
                // active host in this list preserves its sidebar position too.
                let mut hosts: Vec<HostRef> = self
                    .host_order
                    .iter()
                    .filter_map(|id| self.identity_for(id))
                    .map(|identity| identity.ref_json())
                    .collect();
                if !hosts.iter().any(|host| host.identity() == *active) {
                    hosts.push(active.ref_json());
                }
                LastSession::Remote {
                    user: active.user.clone(),
                    host: active.host.clone(),
                    port: active.port,
                    hosts,
                }
            }
            None => LastSession::Local,
        };
        save_last_session(&self.settings_path, &session);
    }

    /// Root of the active workspace as a remote path, when this is a remote
    /// window.
    pub(super) fn remote_root_string(&self) -> Option<String> {
        if !self.is_remote() {
            return None;
        }
        self.workspaces.active_remote_root().map(str::to_string)
    }

    /// A control channel for work that is not tied to one pane (folder
    /// picker, path lookup). Prefers the active pane, then any pane in the
    /// window.
    pub(super) fn remote_control(&self) -> Option<SshControl> {
        if let Some(pane) = self.active_pane()
            && let Some(control) = &pane.ssh_control
        {
            return Some(control.clone());
        }
        self.panes
            .values()
            .find_map(|pane| pane.ssh_control.clone())
            .or_else(|| self.remote.as_ref().map(|remote| remote.control.clone()))
    }

    /// Clear the picker but keep its generation monotonic, so a late SFTP
    /// reply from a closed dialog cannot repopulate a reopened one.
    pub(super) fn reset_remote_picker(&mut self) {
        let generation = self.remote_picker.generation.wrapping_add(1);
        self.remote_picker = RemotePickerState {
            generation,
            ..RemotePickerState::default()
        };
    }

    fn remote_config(&self) -> Option<SshConfig> {
        let remote = self.remote.as_ref()?;
        let mut config = remote.config.clone();
        config.cols = 100;
        config.rows = 28;
        // New panes follow the current setting instead of the value that was
        // active when the window connected.
        config.inactivity_timeout = self.ssh_inactivity_timeout();
        Some(config)
    }

    /// Open the window that owns this SSH connection. Called after the shell
    /// is authenticated and its `pwd` is known.
    ///
    /// A connection made *from* another remote window joins that window when
    /// `multi_host_window` is on, or when the host is already one of its rows
    /// (a reconnect from the sidebar). It never joins a local window: local
    /// and SSH panes are never mixed.
    pub(super) fn open_remote_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        session: SshSession,
        config: SshConfig,
        home: String,
        shell: String,
        extra_hosts: Vec<HostIdentity>,
    ) -> Result<(), String> {
        let identity = HostIdentity::new(&config.user, &config.host, config.port);
        let registered =
            self.active_host.as_ref() == Some(&identity) || self.hosts.contains_key(&identity.id());
        if joins_current_remote_window(
            self.is_remote(),
            self.settings.multi_host_window,
            registered,
        ) {
            self.attach_remote_host(window, cx, session, config, home, shell);
            return Ok(());
        }
        let title = format!("{} — {}@{}", cob_brand::NAME, config.user, config.host);
        let remote = RemoteWindow {
            host: config.host.clone(),
            port: config.port,
            user: config.user.clone(),
            home,
            shell,
            control: session.control.clone(),
            config,
        };
        let options = self.window_options(title, cx);
        let handle = cx
            .open_window(options, move |window, cx| {
                cx.new(|cx| CobDeckApp::new_remote(window, cx, remote, session, extra_hosts))
            })
            .map_err(|error| format!("cannot open the SSH window: {error}"))?;
        // Connecting should feel like VS Code: the new remote window comes to
        // the front instead of leaving focus on the local window.
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        Ok(())
    }

    /// Join one more host to this remote window. The outgoing host's live
    /// state is stashed, the incoming host's workspace/layout state is loaded
    /// (or reused when reconnecting), and the connection becomes that host's
    /// first tab. Sessions of the outgoing host keep running.
    pub(super) fn attach_remote_host(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        session: SshSession,
        config: SshConfig,
        home: String,
        shell: String,
    ) {
        let identity = HostIdentity::new(&config.user, &config.host, config.port);
        let host_id = identity.id();
        // A pending session or an in-flight home adoption belongs to the
        // host this window had; neither may spill into the joined host.
        self.remote_home_generation = self.remote_home_generation.wrapping_add(1);
        self.remote_backend_generation = self.remote_backend_generation.wrapping_add(1);
        self.discard_pending_remote_session();
        self.reset_remote_picker();
        self.remote_fs_error = None;
        // Connecting again to a host that is already live adds a tab instead
        // of replacing its state.
        if self.host_is_connected(&host_id) {
            if self.active_host_id().as_deref() != Some(host_id.as_str()) {
                self.switch_host(&host_id, window, cx);
            }
            if let Some(workspace_id) = self.workspaces.active_id().map(str::to_string) {
                let root = self.remote_root_string();
                self.finish_remote_connection(
                    &host_id,
                    &workspace_id,
                    root.clone(),
                    root,
                    session,
                    RemoteInsert::Tab { name: None },
                    cx,
                );
            } else {
                session.terminal.kill();
            }
            self.resume_pending_host_request(&host_id, window, cx);
            return;
        }
        let target_was_active = self.active_host_id().as_deref() == Some(host_id.as_str());
        if target_was_active && !self.layout.tabs.is_empty() {
            // A fresh connection replaces the old transport. Snapshot the
            // current layouts before their sessions are discarded so the
            // active workspace can be restored from the saved copy. An empty
            // live layout means the user already disconnected (or closed every
            // tab); persisting it would delete the saved layout we need.
            self.persist_layouts(cx);
        }
        let mut target_state = if target_was_active {
            // Reconnecting the active host reuses its in-memory workspaces,
            // layouts and editor state; only the connection is new.
            HostState::take_active(self)
        } else {
            match self.hosts.remove(&host_id) {
                Some(slot) => slot.state,
                None => HostState::load(&self.global_state_path, &identity),
            }
        };
        // Stash the outgoing active host. Its panes keep running.
        if !target_was_active && let Some(current) = self.active_host.clone() {
            self.persist_layouts(cx);
            self.persist_workspace_state();
            let was_connected = self.remote.is_some();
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
        } else if self.active_host.is_none() {
            self.layout = Layout::new();
            self.panes.clear();
            self.editors.clear();
            self.active_editor = 0;
            self.nav = NavigationHistory::default();
        }
        let remote = RemoteWindow {
            host: config.host.clone(),
            port: config.port,
            user: config.user.clone(),
            home,
            shell,
            control: session.control.clone(),
            config,
        };
        target_state.remote = Some(remote);
        self.active_host = Some(identity);
        self.active_connection = HostConnection::Connected;
        self.active_connection_error = None;
        target_state.install(self);
        self.install_active_space();
        // The other workspaces keep their layout, editors and nav, but their
        // panes belong to the connection that just went away. Drop those
        // sessions; `load_workspace_runtime` reconnects the leaves when the
        // workspace is opened.
        for space in self.spaces.values_mut() {
            for pane in space.panes.values() {
                pane.session.kill();
            }
            space.panes.clear();
            // A restore started on the old transport may still be marked as
            // connecting; clear those ids so opening the workspace starts a
            // fresh connection for every leaf.
            for tab in &space.layout.tabs {
                for pane_id in tab.leaves() {
                    self.pending_panes.remove(pane_id);
                }
            }
        }
        if !self.host_order.iter().any(|id| id == &host_id) {
            self.host_order.push(host_id.clone());
        }
        self.remote_fs_pending = None;
        self.remote_fs_retry_pane = None;
        self.remote_agents_scanning = false;
        self.error = None;
        self.apply_font_size(cx);
        self.pending_remote_session = Some(session);
        // Reuse this host's last workspace (the pending session becomes its
        // first tab) or open `~` when it has none.
        self.open_remote_start_workspace(window, cx);
        self.record_last_session();
        self.persist_state();
        self.persist_layouts(cx);
        self.scan_agents(cx);
        self.resume_pending_host_request(&host_id, window, cx);
        cx.notify();
    }

    /// Open a separate local window. A remote window never hosts local panes,
    /// so this is the way back to a local shell while staying connected.
    /// Shared sizing and titlebar policy for every window this app opens.
    /// Keeping it in one place stops the first window, later local windows and
    /// remote windows from drifting apart.
    pub(super) fn window_options(
        &self,
        title: impl Into<gpui::SharedString>,
        cx: &mut Context<Self>,
    ) -> WindowOptions {
        let display = Bounds::maximized(None, cx);
        let display_width = f32::from(display.size.width);
        let display_height = f32::from(display.size.height);
        // New windows always open at the fixed default size; the saved size
        // belongs to the startup window and is only restored there.
        let (width, height) = crate::default_window_size(display_width, display_height);
        let fitted = crate::initial_window_size(width, height, display_width, display_height);
        let bounds = Bounds::centered(None, size(px(fitted.width), px(fitted.height)), cx);
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_min_size: Some(size(px(fitted.min_width), px(fitted.min_height))),
            ..Default::default()
        }
    }

    pub(super) fn open_local_window(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let options = self.window_options(cob_brand::NAME, cx);
        let handle = cx
            .open_window(options, |window, cx| {
                cx.new(|cx| CobDeckApp::new(window, cx, false))
            })
            .map_err(|error| {
                format!(
                    "{}: {error}",
                    self.tr("Cannot open a local window", "无法打开本地窗口")
                )
            })?;
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        Ok(())
    }

    /// Reuse the host's last active workspace when it has one. The window's
    /// initial shell becomes that workspace's first tab, entering its root
    /// only when it differs from the login directory. A host that has no
    /// saved workspace opens `~` instead; the folder picker is a fallback.
    pub(super) fn open_remote_start_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.remote.is_none() {
            return;
        }
        let active = self.workspaces.active_id().map(str::to_string);
        let root = self.workspaces.active_remote_root().map(str::to_string);
        if let (Some(id), Some(root)) = (active, root) {
            self.install_pending_remote_session(&id, &root, cx);
            self.switch_workspace(&id, window, cx);
            // The same-workspace branch of `switch_workspace` loads a space
            // without running the usual focus path.
            self.focus_active(window, cx);
            self.persist_state();
            self.persist_layouts(cx);
            self.scan_agents(cx);
        } else {
            self.sync_workspace_fs(cx);
            self.persist_state();
            self.persist_layouts(cx);
            self.scan_agents(cx);
            self.open_remote_home_workspace(window, cx);
        }
    }

    /// Startup: reconnect the saved host with its stored credentials. The
    /// local window is only a loading screen; on success a remote window opens
    /// and the loading window is removed, on failure local content and a
    /// prefilled SSH form replace the overlay.
    pub(super) fn start_remote_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(startup) = self.startup_remote.clone() else {
            return;
        };
        let Some(saved) = self
            .connections
            .find_saved(&startup.host, startup.port, &startup.user)
            .cloned()
        else {
            self.finish_remote_restore_failure(
                None,
                self.tr(
                    "No saved SSH profile for this host. Enter the password and connect again.",
                    "没有此主机的已保存会话。请输入密码后重新连接。",
                )
                .to_string(),
                window,
                cx,
            );
            return;
        };
        let (user, auth) = match self.connections.auth_for_saved(&saved) {
            Ok(auth) => auth,
            Err(error) => {
                self.finish_remote_restore_failure(Some(saved), error, window, cx);
                return;
            }
        };
        let config = SshConfig {
            host: saved.host.clone(),
            port: saved.port,
            user,
            auth,
            cols: SSH_TERMINAL_COLS,
            rows: SSH_TERMINAL_ROWS,
            scrollback: 10_000,
            accept_unknown_host_key: saved.accept_unknown_host_key,
            known_hosts_path: None,
            known_hosts_fallback_path: Some(self.known_hosts_fallback.clone()),
            inactivity_timeout: self.ssh_inactivity_timeout(),
        };

        self.startup_generation = self.startup_generation.wrapping_add(1);
        let generation = self.startup_generation;
        let extra_hosts = startup.hosts.clone();
        let (tx, rx) = async_channel::bounded(1);
        let mut connect_config = config.clone();
        connect_config.resolve_alias();
        runtime::runtime().spawn(async move {
            let result = async {
                let session = tokio::time::timeout(
                    SSH_CONNECT_TIMEOUT,
                    cob_ssh::connect_session(connect_config),
                )
                .await
                .map_err(|_| "SSH connection timed out.".to_string())?
                .map_err(|error| format!("{error:#}"))?;
                let control = session.control.clone();
                let shell_control = control.clone();
                // Both probes are independent; run them concurrently so the
                // window opens after one round trip instead of two.
                let (pwd_result, shell) = tokio::join!(
                    tokio::time::timeout(
                        Duration::from_secs(6),
                        control.exec("pwd", Duration::from_secs(6), 4096),
                    ),
                    probe_remote_shell(&shell_control),
                );
                let pwd = match pwd_result {
                    Ok(Ok(output)) => output.stdout_text().trim().to_string(),
                    Ok(Err(error)) => return Err(format!("{error:#}")),
                    Err(_) => return Err("remote pwd timed out".to_string()),
                };
                if !pwd.starts_with('/') {
                    return Err("remote pwd did not return an absolute path".to_string());
                }
                Ok((session, pwd, shell))
            }
            .await;
            let _ = tx.send(result).await;
        });

        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let current =
                    this.startup_generation == generation && this.startup_remote.is_some();
                match result {
                    Ok((session, pwd, shell)) => {
                        if !current {
                            session.terminal.kill();
                            return;
                        }
                        match this.open_remote_window(
                            window,
                            cx,
                            session,
                            config,
                            pwd,
                            shell,
                            extra_hosts.clone(),
                        ) {
                            Ok(()) => {
                                // The remote window is already open; removing
                                // this loading window cannot quit the app.
                                window.remove_window();
                            }
                            Err(error) => {
                                this.finish_remote_restore_failure(Some(saved), error, window, cx);
                            }
                        }
                    }
                    Err(error) => {
                        if current {
                            this.finish_remote_restore_failure(Some(saved), error, window, cx);
                        }
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Fall back to a normal local window after a failed automatic reconnect,
    /// with the SSH form prefilled and focused on the secret field.
    pub(super) fn finish_remote_restore_failure(
        &mut self,
        saved: Option<SavedSession>,
        error: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(startup) = self.startup_remote.take() else {
            return;
        };
        self.startup_generation = self.startup_generation.wrapping_add(1);
        self.initialize_local_session(window, cx);
        if let Some(saved) = &saved {
            self.apply_saved_ssh(saved, cx);
        } else {
            self.fill_ssh_account(&startup.user, &startup.host, startup.port, cx);
        }
        self.show_ssh_picker = false;
        self.show_ssh = true;
        self.ssh.error = Some(error);
        self.error = None;
        self.focus_ssh_secret(window, cx);
        cx.notify();
    }

    /// Keep using a local window when the user declines the automatic remote
    /// restore. The in-flight connection is discarded by its generation.
    pub(super) fn cancel_remote_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.startup_remote.take().is_none() {
            return;
        }
        self.startup_generation = self.startup_generation.wrapping_add(1);
        self.initialize_local_session(window, cx);
        cx.notify();
    }

    /// Turn the connection that opened the window into the workspace the user
    /// picked. A saved remote layout is replayed there: the new session fills
    /// its stored active pane and every other pane gets its own connection.
    /// The workspace is the active one on startup/reconnect, so the restored
    /// layout is installed directly; a brand-new workspace (folder picker)
    /// goes into a `SpaceRuntime` for `switch_workspace` to activate.
    fn install_pending_remote_session(
        &mut self,
        workspace_id: &str,
        root: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.pending_remote_session.take() else {
            return;
        };
        let Some(host_id) = self.active_host_id() else {
            session.terminal.kill();
            return;
        };
        let target_is_active = self.workspaces.active_id() == Some(workspace_id);
        let root = root.to_string();
        // Validate before handing the session to the planner: a stored layout
        // with a local pane (or no panes) must fall back to one fresh tab, and
        // the already-connected session must survive that fallback.
        let stored = self.stored_layouts.spaces.get(workspace_id).cloned();
        let restorable = stored
            .as_ref()
            .is_some_and(|stored| restored_remote_leaves(stored).is_some());
        if restorable {
            let stored = stored.expect("a restorable space is stored");
            let plan = self
                .prepare_restored_remote_plan(&stored, &root, Some(session), cx)
                .expect("a validated stored remote space yields a plan");
            if target_is_active {
                self.layout = plan.layout;
                self.panes = plan.panes;
                self.focus_pending = plan.focus_pane.clone();
            } else {
                self.spaces.insert(
                    workspace_id.to_string(),
                    SpaceRuntime {
                        layout: plan.layout,
                        panes: plan.panes,
                        editors: Vec::new(),
                        active_editor: 0,
                        nav: NavigationHistory::default(),
                    },
                );
            }
            self.start_restored_remote_plan(&host_id, workspace_id, &root, plan.leaves, cx);
            return;
        }
        let pane_id = self.fresh_pane_id();
        let (pane_id, pane) = self.build_remote_pane(pane_id, cx, session, Some(root.clone()));
        // A restored or picked workspace may differ from the login directory.
        // Move the shell into its workspace root; a new home workspace needs
        // no command at all.
        self.write_remote_start_dir(&pane, Some(&root));
        let mut layout = Layout::new();
        let tab_id = self.fresh_layout_id('t');
        layout.add_tab(TabLayout::new(tab_id, "1".to_string(), pane_id.clone()));
        let mut panes = HashMap::new();
        panes.insert(pane_id.clone(), pane);
        if target_is_active {
            self.layout = layout;
            self.panes = panes;
            self.focus_pending = Some(pane_id);
        } else {
            self.spaces.insert(
                workspace_id.to_string(),
                SpaceRuntime {
                    layout,
                    panes,
                    editors: Vec::new(),
                    active_editor: 0,
                    nav: NavigationHistory::default(),
                },
            );
        }
    }

    /// Build the layout and pane set for a stored remote space. `pending` is
    /// the session that already opened the window; it fills the stored active
    /// pane. Panes still in `leaves` are connected after the caller installs
    /// the layout.
    fn prepare_restored_remote_plan(
        &mut self,
        stored: &StoredSpace,
        root: &str,
        pending: Option<SshSession>,
        cx: &mut Context<Self>,
    ) -> Option<RestoredRemotePlan> {
        let joined = restored_remote_leaves(stored)?;
        let active_pane = stored
            .layout
            .active()
            .and_then(|tab| tab.active_pane.clone());
        let active_tab = stored.layout.active_tab.clone();
        let focus_target = active_pane
            .clone()
            .filter(|id| joined.iter().any(|leaf| &leaf.pane_id == id))
            .or_else(|| {
                // A layout with no usable active pane focuses the first leaf
                // of its active tab (or of the first tab) instead of an
                // unrelated tab.
                joined
                    .iter()
                    .find(|leaf| Some(&leaf.tab_id) == active_tab.as_ref())
                    .or_else(|| joined.first())
                    .map(|leaf| leaf.pane_id.clone())
            });
        let pending_pane = pending.as_ref().and_then(|_| {
            focus_target
                .clone()
                .filter(|id| joined.iter().any(|leaf| &leaf.pane_id == id))
                .or_else(|| joined.first().map(|leaf| leaf.pane_id.clone()))
        });
        for leaf in &joined {
            self.pending_panes.insert(leaf.pane_id.clone());
        }
        let mut panes = HashMap::new();
        if let Some(session) = pending {
            let pane_id = pending_pane.clone().expect("a pending session has a pane");
            let (pane_id, mut pane) =
                self.build_remote_pane(pane_id, cx, session, Some(root.to_string()));
            if let Some(leaf) = joined.iter().find(|leaf| leaf.pane_id == pane_id) {
                if !leaf.title.trim().is_empty() {
                    pane.title = leaf.title.clone();
                }
                self.write_remote_start_dir(&pane, leaf.start_dir.as_deref().or(Some(root)));
            }
            self.pending_panes.remove(&pane_id);
            panes.insert(pane_id, pane);
        }
        let leaves = joined
            .into_iter()
            .filter(|leaf| Some(&leaf.pane_id) != pending_pane.as_ref())
            .map(|leaf| RestoredRemoteLeaf {
                focus: focus_target.as_deref() == Some(leaf.pane_id.as_str()),
                tab_id: leaf.tab_id,
                pane_id: leaf.pane_id,
                title: leaf.title,
                start_dir: leaf.start_dir,
            })
            .collect();
        Some(RestoredRemotePlan {
            layout: stored.layout.clone(),
            panes,
            leaves,
            focus_pane: focus_target,
        })
    }

    /// Replay a workspace's stored remote layout into the active slot. Used by
    /// `load_workspace_runtime` after a restart or a host reconnect, when no
    /// live `SpaceRuntime` survived for the workspace.
    pub(super) fn restore_remote_workspace_layout(
        &mut self,
        workspace_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_remote() || self.remote.is_none() {
            return false;
        }
        let Some(host_id) = self.active_host_id() else {
            return false;
        };
        let Some(root) = self.workspaces.active_remote_root().map(str::to_string) else {
            return false;
        };
        let Some(stored) = self.stored_layouts.spaces.get(workspace_id).cloned() else {
            return false;
        };
        let Some(plan) = self.prepare_restored_remote_plan(&stored, &root, None, cx) else {
            return false;
        };
        self.layout = plan.layout;
        self.panes = plan.panes;
        self.focus_pending = plan.focus_pane.clone();
        self.start_restored_remote_plan(&host_id, workspace_id, &root, plan.leaves, cx);
        true
    }

    /// Reconnect the leaves of an installed remote space that have no live
    /// pane. A workspace kept across a host reconnect holds its layout and
    /// editors but its panes were cleared; switching to it starts one
    /// connection per leaf. A normal live space has every leaf in `panes`, so
    /// this is a no-op.
    pub(super) fn start_missing_remote_panes(
        &mut self,
        workspace_id: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.is_remote() || self.remote.is_none() {
            return;
        }
        let Some(host_id) = self.active_host_id() else {
            return;
        };
        let Some(root) = self.workspaces.active_remote_root().map(str::to_string) else {
            return;
        };
        let stored = self.stored_layouts.spaces.get(workspace_id).cloned();
        let active_pane = self.layout.active().and_then(|tab| tab.active_pane.clone());
        let mut leaves = Vec::new();
        for tab in &self.layout.tabs {
            for pane_id in tab.leaves() {
                if self.panes.contains_key(pane_id) || self.pending_panes.contains(pane_id) {
                    continue;
                }
                let config = stored.as_ref().and_then(|stored| stored.panes.get(pane_id));
                if config.is_some_and(|pane| pane.local) {
                    continue;
                }
                let title = config.map(|pane| pane.title.clone()).unwrap_or_default();
                let start_dir = config
                    .and_then(|pane| pane.cwd.as_ref())
                    .and_then(|cwd| cwd.to_str())
                    .filter(|dir| dir.starts_with('/') && !dir.contains(['\0', '\n', '\r']))
                    .map(str::to_string);
                leaves.push(RestoredRemoteLeaf {
                    focus: active_pane.as_deref() == Some(pane_id),
                    tab_id: tab.id.clone(),
                    pane_id: pane_id.to_string(),
                    title,
                    start_dir,
                });
            }
        }
        if leaves.is_empty() {
            return;
        }
        for leaf in &leaves {
            self.pending_panes.insert(leaf.pane_id.clone());
        }
        self.start_restored_remote_plan(&host_id, workspace_id, &root, leaves, cx);
    }

    /// Start one SSH connection per restored pane that still needs one. The
    /// layout must already be installed so `finish_remote_connection` can find
    /// its tab/pane.
    fn start_restored_remote_plan(
        &mut self,
        host_id: &str,
        workspace_id: &str,
        root: &str,
        mut leaves: Vec<RestoredRemoteLeaf>,
        cx: &mut Context<Self>,
    ) {
        // The stored active pane resolves the workspace's SFTP backend, so
        // give its connection a head start over the others.
        leaves.sort_by_key(|leaf| !leaf.focus);
        for leaf in leaves {
            self.start_remote_connection(
                host_id.to_string(),
                workspace_id.to_string(),
                Some(root.to_string()),
                Some(leaf.start_dir.unwrap_or_else(|| root.to_string())),
                RemoteInsert::Restore {
                    pane_id: leaf.pane_id,
                    tab_id: leaf.tab_id,
                    title: leaf.title,
                    focus: leaf.focus,
                },
                cx,
            );
        }
    }

    /// Drop the connection that opened the window when the user picks a
    /// different route (an existing workspace) instead of choosing a folder.
    pub(super) fn discard_pending_remote_session(&mut self) {
        if let Some(session) = self.pending_remote_session.take() {
            session.terminal.kill();
        }
    }

    /// Enter `dir` in a freshly connected shell when it is not the login
    /// directory. The shell buffers the line until its prompt is ready, so no
    /// output is parsed or replayed.
    fn write_remote_start_dir(&self, pane: &PaneRuntime, dir: Option<&str>) {
        let Some(dir) = dir.filter(|dir| {
            dir.starts_with('/')
                && !dir.contains('\0')
                && !dir.contains('\n')
                && !dir.contains('\r')
        }) else {
            log::warn!("remote start directory was missing or invalid: {dir:?}");
            return;
        };
        if self
            .remote
            .as_ref()
            .is_some_and(|remote| remote.home == dir)
        {
            log::info!("remote start directory is the login directory: {dir}");
            return;
        }
        log::info!("remote start directory: {dir}");
        pane.session.write_text(format!("cd -- {}\r", shq(dir)));
    }

    /// Import the host's own shell history once per window, so suggestions use
    /// the commands the user ran on that server before this feature existed
    /// (or before CobDeck was open). Text typed in this pane is recorded
    /// separately when Enter submits it.
    fn import_remote_history(&mut self, control: &SshControl) {
        if std::mem::replace(&mut self.remote_history_imported, true) {
            return;
        }
        let control = control.clone();
        let store = self.command_history.clone();
        runtime::runtime().spawn(async move {
            let script = "sh -c 'for f in \"$HOME/.bash_history\" \"$HOME/.zsh_history\" \
                 \"$HOME/.local/share/fish/fish_history\"; do \
                 if [ -r \"$f\" ]; then tail -n 2000 \"$f\" 2>/dev/null || cat \"$f\"; fi; \
                 done'";
            let Ok(output) = control
                .exec(script, Duration::from_secs(6), 512 * 1024)
                .await
            else {
                return;
            };
            if output.timed_out || output.rejected || output.stdout.is_empty() {
                return;
            }
            let mut commands = crate::command_history::parse_history(&output.stdout_text());
            // The history file is oldest-first; the store is most-recent first.
            commands.reverse();
            log::debug!(
                "command history: imported {} remote commands",
                commands.len()
            );
            store.import_older(commands);
        });
    }

    /// The default title for a new SSH pane: the remote shell's name, the same
    /// way a local pane is named after its shell. The host is still named by
    /// the window title and the host row, so the sidebar does not repeat
    /// `user@host` on every session row.
    pub(super) fn remote_shell_title(&self) -> String {
        self.remote
            .as_ref()
            .map(|remote| remote.shell.clone())
            .filter(|shell| !shell.is_empty())
            .unwrap_or_else(|| "ssh".to_string())
    }

    fn build_remote_pane(
        &mut self,
        pane_id: String,
        cx: &mut Context<Self>,
        session: SshSession,
        root: Option<String>,
    ) -> (String, PaneRuntime) {
        let SshSession {
            terminal,
            control,
            remote_ip,
            warning,
        } = session;
        // A host key that could not be persisted is only discovered during
        // connection; report it for every tab, not just the window's first
        // session.
        if let Some(message) = warning {
            self.error = Some(message);
        }
        let handle = Arc::new(terminal);
        // SSH sessions are created by `cob-ssh`, which knows nothing about the
        // UI theme; give the actor the active palette before its first frame.
        handle.set_palette(self.theme.terminal());
        handle.set_frame_interval(crate::gpu::frame_interval());
        let title = self.unique_title(&self.remote_shell_title());
        let kind = handle.kind();
        // Seed suggestions from the commands the user already ran on this host.
        self.import_remote_history(&control);
        let search_placeholder = self.tr("search…", "搜索…");
        let history = self.command_history.clone();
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
        let registry = resolve_registry(&self.settings.agents, &self.settings.disabled_agents);
        Self::spawn_remote_agent_watch(handle.clone(), control.clone(), registry);
        let pane = PaneRuntime {
            session: handle,
            view,
            subscription: Some(subscription),
            title,
            kind,
            cwd: None,
            program: None,
            args: Vec::new(),
            ssh_control: Some(control),
            ssh_ip: remote_ip,
            remote_fs: None,
            remote_root: root,
            visible: false,
        };
        (pane_id, pane)
    }

    /// Open one more SSH connection for a tab or split in the active remote
    /// workspace.
    pub(super) fn spawn_remote_tab_named(
        &mut self,
        name: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(workspace_id) = self.workspaces.active_id().map(str::to_string) else {
            self.error = Some(
                self.tr("No remote workspace is active.", "没有活动的远程工作区。")
                    .to_string(),
            );
            cx.notify();
            return false;
        };
        let Some(host_id) = self.active_host_id() else {
            return false;
        };
        let root = self.remote_root_string();
        self.start_remote_connection(
            host_id,
            workspace_id,
            root.clone(),
            root,
            RemoteInsert::Tab { name },
            cx,
        );
        true
    }

    pub(super) fn split_remote_pane(
        &mut self,
        tab_id: String,
        pane_id: String,
        direction: SplitDirection,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace_id) = self.workspaces.active_id().map(str::to_string) else {
            return;
        };
        let Some(host_id) = self.active_host_id() else {
            return;
        };
        let root = self.remote_root_string();
        // Reserve the new half of the split now so the layout change is
        // immediate; the pane shows "connecting…" until the session lands.
        // Opening the connection used to leave the window unchanged for as
        // long as the probe and handshake took, which read as a freeze.
        let new_pane_id = self.fresh_pane_id();
        let split_id = self.fresh_layout_id('s');
        if !self.layout.split_pane(
            &tab_id,
            &pane_id,
            direction,
            split_id,
            new_pane_id.clone(),
            0.5,
        ) {
            return;
        }
        self.layout.set_active_pane(&tab_id, &new_pane_id);
        self.pending_panes.insert(new_pane_id.clone());
        // Do not persist the half-open split: if the app exits before the
        // connection lands, the previous layout must survive intact.
        cx.notify();
        let control = self
            .panes
            .get(&pane_id)
            .and_then(|pane| pane.ssh_control.clone());
        let target = RemoteInsert::Split {
            tab_id,
            new_pane_id: new_pane_id.clone(),
        };
        let Some(control) = control else {
            self.start_remote_connection(host_id, workspace_id, root.clone(), root, target, cx);
            return;
        };
        let Some(config) = self.remote_config() else {
            self.cancel_pending_split(&host_id, &workspace_id, &new_pane_id, cx);
            self.error = Some(
                self.tr(
                    "This window is not connected to SSH.",
                    "此窗口没有 SSH 连接。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };
        // A split starts where this pane's shell is now, including a manual
        // `cd`. The probe runs at the same time as the new connection, so it
        // adds no round trip to a normal split. It gets the same bounded budget
        // as quick-open; a one-second wrapper used to expire between its two
        // exec requests and silently fall back to the workspace root.
        let split_started = Instant::now();
        let connect_rx = self.begin_pending_connection(&new_pane_id, config);
        let (probe_tx, probe_rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let started = Instant::now();
            let cwd = probe_remote_shell_cwd(&control).await;
            log::info!(
                "remote split: cwd probe {:?} in {:?}",
                cwd,
                started.elapsed()
            );
            let _ = probe_tx.send(cwd).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = connect_rx.recv().await else {
                return;
            };
            let result = match result {
                Ok(session) => {
                    // The probe has been running alongside the connection;
                    // on success its answer (or its absence) is the start dir.
                    let probed = probe_rx.recv().await.ok().flatten();
                    Ok((session, probed))
                }
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| match result {
                Ok((session, probed)) => {
                    let cwd_missing = probed.is_none();
                    let start = probed.or_else(|| root.clone());
                    this.finish_remote_connection(
                        &host_id,
                        &workspace_id,
                        root,
                        start,
                        session,
                        target,
                        cx,
                    );
                    if cwd_missing
                        && this.active_host_id().as_deref() == Some(host_id.as_str())
                        && this.workspaces.active_id() == Some(workspace_id.as_str())
                    {
                        this.error = Some(
                            this.tr(
                                "Could not read the source pane's current directory; \
                                 the split started at the workspace root.",
                                "无法读取源窗格的当前目录，分屏已回退到工作区根目录。",
                            )
                            .to_string(),
                        );
                        cx.notify();
                    }
                    log::info!("remote split: ready in {:?}", split_started.elapsed());
                }
                Err(error) => {
                    // The user closed the half-open pane while it connected:
                    // the layout node is already gone and the failure (usually
                    // our own abort) is expected, not something to report.
                    let still_pending = match &target {
                        RemoteInsert::Split { new_pane_id, .. } => {
                            this.pending_panes.contains(new_pane_id)
                        }
                        RemoteInsert::Restore { pane_id, .. } => {
                            this.pending_panes.contains(pane_id)
                        }
                        RemoteInsert::Tab { .. } => true,
                    };
                    if let RemoteInsert::Split { new_pane_id, .. } = &target {
                        this.cancel_pending_split(&host_id, &workspace_id, new_pane_id, cx);
                    }
                    if still_pending
                        && this.active_host_id().as_deref() == Some(host_id.as_str())
                        && this.workspaces.active_id() == Some(workspace_id.as_str())
                    {
                        this.error = Some(error);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Register an abort handle for a connection that is about to open and
    /// return the channel its result arrives on.
    fn begin_pending_connection(
        &mut self,
        pane_id: &str,
        config: SshConfig,
    ) -> async_channel::Receiver<Result<SshSession, String>> {
        let (handle, cancel) = PendingConnection::new();
        self.pending_connections.insert(pane_id.to_string(), handle);
        connect_remote_session(config, Some(cancel))
    }

    /// Forget the abort handle once the connection landed or failed.
    fn forget_pending_connection(&mut self, pane_id: &str) {
        self.pending_connections.remove(pane_id);
    }

    /// Abort a connection whose reserved pane is being closed. Dropping the
    /// handshake future closes its socket immediately instead of leaving the
    /// pane "connecting…" until the connection timeout expires.
    pub(super) fn cancel_pending_connection(&mut self, pane_id: &str) {
        if let Some(connection) = self.pending_connections.remove(pane_id) {
            connection.cancel();
        }
    }

    /// Remove the half of a split that was reserved before connecting, when
    /// the connection or authentication fails or the target disappears.
    fn cancel_pending_split(
        &mut self,
        host_id: &str,
        workspace_id: &str,
        pane_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.pending_panes.remove(pane_id);
        self.forget_pending_connection(pane_id);
        if self.active_host_id().as_deref() != Some(host_id) {
            cx.notify();
            return;
        }
        if self.workspaces.active_id() == Some(workspace_id) {
            self.close_pane(pane_id, cx);
            return;
        }
        if let Some(space) = self.spaces.get_mut(workspace_id)
            && let Some(tab_id) = space.layout.pane_tab(pane_id).map(|tab| tab.id.clone())
        {
            space.layout.remove_pane(&tab_id, pane_id);
            if space.layout.tab(&tab_id).is_some_and(|tab| tab.is_empty()) {
                space.layout.remove_tab(&tab_id);
            }
        }
        cx.notify();
    }

    /// Drop a restored pane whose connection failed. The stored layout keeps
    /// the tab, so a later reconnect can retry it; the live layout loses only
    /// the pane that could not land.
    fn cancel_pending_restore(
        &mut self,
        host_id: &str,
        workspace_id: &str,
        pane_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.pending_panes.remove(pane_id);
        self.forget_pending_connection(pane_id);
        if self.active_host_id().as_deref() != Some(host_id) {
            cx.notify();
            return;
        }
        if self.workspaces.active_id() == Some(workspace_id) {
            if let Some(tab_id) = self.layout.pane_tab(pane_id).map(|tab| tab.id.clone()) {
                self.layout.remove_pane(&tab_id, pane_id);
                if self.layout.tab(&tab_id).is_some_and(|tab| tab.is_empty()) {
                    self.layout.remove_tab(&tab_id);
                }
            }
            // The failed pane may have been the one holding the workspace's
            // file backend; try another live pane.
            self.ensure_remote_workspace(cx);
        } else if let Some(space) = self.spaces.get_mut(workspace_id)
            && let Some(tab_id) = space.layout.pane_tab(pane_id).map(|tab| tab.id.clone())
        {
            space.layout.remove_pane(&tab_id, pane_id);
            if space.layout.tab(&tab_id).is_some_and(|tab| tab.is_empty()) {
                space.layout.remove_tab(&tab_id);
            }
        }
        cx.notify();
    }

    fn start_remote_connection(
        &mut self,
        host_id: String,
        workspace_id: String,
        root: Option<String>,
        start_dir: Option<String>,
        target: RemoteInsert,
        cx: &mut Context<Self>,
    ) {
        let Some(config) = self.remote_config() else {
            match &target {
                RemoteInsert::Split { new_pane_id, .. } => {
                    self.cancel_pending_split(&host_id, &workspace_id, new_pane_id, cx);
                }
                RemoteInsert::Restore { pane_id, .. } => {
                    self.cancel_pending_restore(&host_id, &workspace_id, pane_id, cx);
                }
                RemoteInsert::Tab { .. } => {}
            }
            self.error = Some(
                self.tr(
                    "This window is not connected to SSH.",
                    "此窗口没有 SSH 连接。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };
        // A split or restored pane already has a reserved layout node, so its
        // connection can be aborted from that pane's header. A new tab has no
        // placeholder to close; it keeps the plain, non-cancellable path.
        let rx = match &target {
            RemoteInsert::Split { new_pane_id, .. } => {
                self.begin_pending_connection(new_pane_id, config)
            }
            RemoteInsert::Restore { pane_id, .. } => self.begin_pending_connection(pane_id, config),
            RemoteInsert::Tab { .. } => connect_remote_session(config, None),
        };
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| match result {
                Ok(session) => {
                    this.finish_remote_connection(
                        &host_id,
                        &workspace_id,
                        root,
                        start_dir,
                        session,
                        target,
                        cx,
                    );
                }
                Err(error) => {
                    // A pane closed while its connection opened has no layout
                    // node left; its late failure (usually our own abort) is
                    // not something to report.
                    let still_pending = match &target {
                        RemoteInsert::Split { new_pane_id, .. } => {
                            this.pending_panes.contains(new_pane_id)
                        }
                        RemoteInsert::Restore { pane_id, .. } => {
                            this.pending_panes.contains(pane_id)
                        }
                        RemoteInsert::Tab { .. } => true,
                    };
                    match &target {
                        RemoteInsert::Split { new_pane_id, .. } => {
                            this.cancel_pending_split(&host_id, &workspace_id, new_pane_id, cx);
                        }
                        RemoteInsert::Restore { pane_id, .. } => {
                            this.cancel_pending_restore(&host_id, &workspace_id, pane_id, cx);
                        }
                        RemoteInsert::Tab { .. } => {}
                    }
                    if still_pending
                        && this.active_host_id().as_deref() == Some(host_id.as_str())
                        && this.workspaces.active_id() == Some(workspace_id.as_str())
                    {
                        this.error = Some(error);
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn finish_remote_connection(
        &mut self,
        host_id: &str,
        workspace_id: &str,
        root: Option<String>,
        start_dir: Option<String>,
        session: SshSession,
        target: RemoteInsert,
        cx: &mut Context<Self>,
    ) {
        // The connection landed; the reserved pane no longer needs an abort
        // handle whatever happens to it below.
        match &target {
            RemoteInsert::Split { new_pane_id, .. } => self.forget_pending_connection(new_pane_id),
            RemoteInsert::Restore { pane_id, .. } => self.forget_pending_connection(pane_id),
            RemoteInsert::Tab { .. } => {}
        }
        // The connection was started for another host and the user switched
        // away while it opened. Pane ids and workspace ids are only unique
        // inside one host; inserting the session now could hand it to the
        // wrong host's layout.
        if self.active_host_id().as_deref() != Some(host_id) {
            session.terminal.kill();
            match &target {
                RemoteInsert::Split { new_pane_id, .. } => {
                    self.pending_panes.remove(new_pane_id);
                }
                RemoteInsert::Restore { pane_id, .. } => {
                    self.pending_panes.remove(pane_id);
                }
                RemoteInsert::Tab { .. } => {}
            }
            return;
        }
        let active = self.workspaces.active_id() == Some(workspace_id);
        if !active && !self.spaces.contains_key(workspace_id) {
            // The workspace was closed while the connection was opening.
            session.terminal.kill();
            match &target {
                RemoteInsert::Split { new_pane_id, .. } => {
                    self.pending_panes.remove(new_pane_id);
                }
                RemoteInsert::Restore { pane_id, .. } => {
                    self.pending_panes.remove(pane_id);
                }
                RemoteInsert::Tab { .. } => {}
            }
            return;
        }
        let pane_id = match &target {
            RemoteInsert::Tab { .. } => self.fresh_pane_id(),
            RemoteInsert::Split { new_pane_id, .. } => new_pane_id.clone(),
            RemoteInsert::Restore { pane_id, .. } => pane_id.clone(),
        };
        let (pane_id, mut pane) = self.build_remote_pane(pane_id, cx, session, root);
        self.write_remote_start_dir(&pane, start_dir.as_deref());

        match target {
            RemoteInsert::Tab { name } => {
                let tab_id = self.fresh_layout_id('t');
                if active {
                    let title = name
                        .filter(|name| !name.trim().is_empty())
                        .unwrap_or_else(|| self.next_tab_name());
                    self.panes.insert(pane_id.clone(), pane);
                    self.layout
                        .add_tab(TabLayout::new(tab_id, title, pane_id.clone()));
                    self.focus_pending = Some(pane_id);
                    self.ensure_remote_workspace(cx);
                } else if let Some(space) = self.spaces.get_mut(workspace_id) {
                    let title = name
                        .filter(|name| !name.trim().is_empty())
                        .unwrap_or_else(|| {
                            next_numbered_title(
                                space.layout.tabs.iter().map(|tab| tab.title.as_str()),
                            )
                        });
                    space.panes.insert(pane_id.clone(), pane);
                    space.layout.add_tab(TabLayout::new(tab_id, title, pane_id));
                }
                // The tab only exists as a live pane until the layout is
                // snapshotted; closing the window during a slow connection
                // would otherwise lose it.
                self.persist_layouts(cx);
                cx.notify();
            }
            RemoteInsert::Split {
                tab_id,
                new_pane_id,
            } => {
                // The split node was inserted when the connection started;
                // this only fills it with the live pane.
                self.pending_panes.remove(&new_pane_id);
                if active {
                    if self.layout.pane_tab(&new_pane_id).is_some() {
                        self.panes.insert(new_pane_id.clone(), pane);
                        // Only take focus if the user is still looking at this
                        // tab; switching tabs while connecting must not pull
                        // the focus into a hidden one.
                        if self.layout.active_tab.as_deref() == Some(tab_id.as_str()) {
                            self.layout.set_active_pane(&tab_id, &new_pane_id);
                            self.focus_pending = Some(new_pane_id);
                            self.ensure_remote_workspace(cx);
                        }
                        self.persist_layouts(cx);
                    } else {
                        // The user closed the reserved half while it was
                        // connecting.
                        pane.session.kill();
                    }
                } else if let Some(space) = self.spaces.get_mut(workspace_id) {
                    if space.layout.pane_tab(&new_pane_id).is_some() {
                        space.panes.insert(new_pane_id.clone(), pane);
                        if space.layout.active_tab.as_deref() == Some(tab_id.as_str()) {
                            space.layout.set_active_pane(&tab_id, &new_pane_id);
                        }
                    } else {
                        pane.session.kill();
                    }
                } else {
                    pane.session.kill();
                }
                cx.notify();
            }
            RemoteInsert::Restore {
                pane_id,
                tab_id,
                title,
                focus,
            } => {
                // The stored layout already owns the tab/split; this only
                // supplies the session. Keep a stored pane label when there is
                // one, otherwise the shell title generated above stands.
                if !title.trim().is_empty() {
                    pane.title = title;
                }
                if active {
                    if self.layout.pane_tab(&pane_id).is_some() {
                        self.panes.insert(pane_id.clone(), pane);
                        self.pending_panes.remove(&pane_id);
                        if focus
                            && self.layout.active_tab.as_deref() == Some(tab_id.as_str())
                            && self
                                .layout
                                .active()
                                .and_then(|tab| tab.active_pane.as_deref())
                                .is_none_or(|active| active == pane_id.as_str())
                        {
                            self.focus_pending = Some(pane_id.clone());
                        }
                        self.ensure_remote_workspace(cx);
                        self.persist_layouts(cx);
                    } else {
                        // The user closed the tab while it was connecting.
                        pane.session.kill();
                        self.pending_panes.remove(&pane_id);
                    }
                } else if let Some(space) = self.spaces.get_mut(workspace_id) {
                    if space.layout.pane_tab(&pane_id).is_some() {
                        space.panes.insert(pane_id.clone(), pane);
                        self.pending_panes.remove(&pane_id);
                        self.persist_layouts(cx);
                    } else {
                        pane.session.kill();
                        self.pending_panes.remove(&pane_id);
                    }
                } else {
                    pane.session.kill();
                    self.pending_panes.remove(&pane_id);
                }
                cx.notify();
            }
        }
    }

    /// Install the workspace's shared file backend on one pane.
    fn attach_remote_fs(&mut self, pane_id: &str, fs: &RemoteFs) {
        if let Some(pane) = self.panes.get_mut(pane_id) {
            pane.remote_root = Some(fs.root().to_string());
            pane.remote_fs = Some(fs.clone());
        }
    }

    /// Drop the sidebar banner only when it is the SFTP message we own, so an
    /// unrelated error is never cleared by a recovered file backend.
    pub(super) fn clear_remote_fs_error(&mut self) {
        if self.remote_fs_error.is_some()
            && self.error.as_deref() == self.remote_fs_error.as_deref()
        {
            self.error = None;
        }
        self.remote_fs_error = None;
    }

    /// Resolve the workspace's `RemoteFs` once. Workspace switching and the
    /// first tab open it; later tabs reuse the same backend, so the file
    /// manager never opens a second SFTP channel for a new shell. The pending
    /// pane id keeps repeated frames from opening duplicates during that first
    /// resolution.
    pub(super) fn ensure_remote_workspace(&mut self, cx: &mut Context<Self>) {
        if !self.is_remote() {
            return;
        }
        let Some(host_id) = self.active_host_id() else {
            return;
        };
        let Some(workspace_id) = self.workspaces.active_id().map(str::to_string) else {
            return;
        };
        // Disconnect and host switches bump this generation. A resolution
        // started on the previous connection must never be installed on the
        // new one, even when the host and workspace ids are unchanged.
        let generation = self.remote_backend_generation;
        let Some(pane_id) = self.layout.active().and_then(|tab| tab.active_pane.clone()) else {
            return;
        };
        let Some(pane) = self.panes.get(&pane_id) else {
            return;
        };
        if pane.remote_fs.is_some() {
            return;
        }
        let Some(control) = pane.ssh_control.clone() else {
            return;
        };
        let root = pane
            .remote_root
            .clone()
            .or_else(|| self.remote_root_string());
        // The file backend is workspace-scoped, not pane-scoped: every tab and
        // split shares the first pane's `RemoteFs` (same `SshControl` and its
        // cached SFTP subsystem) instead of opening one SFTP channel per shell.
        if let Some(fs) = self.panes.values().find_map(|pane| pane.remote_fs.clone()) {
            self.attach_remote_fs(&pane_id, &fs);
            self.clear_remote_fs_error();
            cx.notify();
            return;
        }
        // Another pane is already resolving the backend; its completion fills
        // every pane that still lacks one. Ignore an id left behind by a
        // workspace switch so it cannot block the new workspace.
        if let Some(pending) = self.remote_fs_pending.clone() {
            if self.panes.contains_key(&pending) {
                return;
            }
            self.remote_fs_pending = None;
        }
        if self.remote_fs_retry_pane.as_deref() != Some(pane_id.as_str()) {
            self.remote_fs_retries = 0;
            self.remote_fs_retry_pane = Some(pane_id.clone());
        }
        self.remote_fs_pending = Some(pane_id.clone());
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let root = match root {
                Some(root) => root,
                None => match control.exec("pwd", Duration::from_secs(6), 4096).await {
                    Ok(output) => {
                        let pwd = output.stdout_text().trim().to_string();
                        if !pwd.starts_with('/') {
                            let _ = tx
                                .send(Err("remote pwd did not return an absolute path".to_string()))
                                .await;
                            return;
                        }
                        pwd
                    }
                    Err(error) => {
                        let _ = tx.send(Err(format!("{error:#}"))).await;
                        return;
                    }
                },
            };
            let fs = RemoteFs::connect(control, root.clone())
                .await
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(Ok((root, fs))).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                // Release the in-flight marker even when the result is
                // dropped, or a superseded resolution would block every later
                // attempt for the same pane.
                if this.remote_fs_pending.as_deref() == Some(pane_id.as_str()) {
                    this.remote_fs_pending = None;
                }
                // The host, the active workspace, or the connection changed
                // while SFTP was opening. `self.panes` is the active
                // workspace's map, so filling it now would give another
                // workspace (or the reconnected one) the old backend and root
                // — FILES would list the wrong machine or directory, and
                // Git/Search would follow it.
                if this.active_host_id().as_deref() != Some(host_id.as_str())
                    || this.workspaces.active_id() != Some(workspace_id.as_str())
                    || this.remote_backend_generation != generation
                {
                    return;
                }
                match result {
                    Ok((_, Ok(fs))) => {
                        this.remote_fs_retries = 0;
                        this.clear_remote_fs_error();
                        // Store the server's canonical root so Git, search and
                        // drag-to-terminal paths agree with SFTP even when the
                        // workspace was a symlink.
                        let root = fs.root().to_string();
                        // The backend is workspace-scoped: fill every tab that
                        // lacks one (a tab opened while this was still pending,
                        // or the pane that resolved it).
                        for pane in this.panes.values_mut() {
                            if pane.remote_fs.is_none() {
                                pane.remote_root = Some(root.clone());
                                pane.remote_fs = Some(fs.clone());
                            }
                        }
                        if this.panes.contains_key(&pane_id) {
                            this.record_connected_ssh(&pane_id, &root);
                        }
                        let active_has_fs = this
                            .layout
                            .active()
                            .and_then(|tab| tab.active_pane.as_deref())
                            .and_then(|id| this.panes.get(id))
                            .is_some_and(|pane| pane.remote_fs.is_some());
                        if active_has_fs {
                            this.sync_git_async(cx);
                            this.sync_tree(cx);
                            this.scan_remote_agents(cx);
                            if this.dock_tab == DockTab::Git {
                                this.refresh_git(cx);
                            }
                        }
                        cx.notify();
                    }
                    Ok((_, Err(error))) => {
                        let active = this
                            .layout
                            .active()
                            .and_then(|tab| tab.active_pane.as_deref())
                            == Some(pane_id.as_str());
                        if active {
                            this.remote_fs_error = Some(error.clone());
                            this.error = Some(error);
                        }
                        this.schedule_remote_fs_retry(pane_id.clone(), cx);
                        cx.notify();
                    }
                    Err(error) => {
                        let active = this
                            .layout
                            .active()
                            .and_then(|tab| tab.active_pane.as_deref())
                            == Some(pane_id.as_str());
                        if active {
                            this.remote_fs_error = Some(error.clone());
                            this.error = Some(error);
                        }
                        this.schedule_remote_fs_retry(pane_id.clone(), cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Retry a failed SFTP setup a bounded number of times with backoff.
    /// Three attempts cover a server that is still starting the subsystem
    /// without hammering a host that will never allow it.
    fn schedule_remote_fs_retry(&mut self, pane_id: String, cx: &mut Context<Self>) {
        const MAX_RETRIES: u32 = 3;
        if self.remote_fs_retries >= MAX_RETRIES {
            return;
        }
        self.remote_fs_retries += 1;
        let attempt = self.remote_fs_retries;
        self.remote_fs_retry_generation = self.remote_fs_retry_generation.wrapping_add(1);
        let generation = self.remote_fs_retry_generation;
        let delay = Duration::from_millis(500u64 << (attempt - 1));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                if this.remote_fs_retry_generation != generation {
                    return;
                }
                if this
                    .layout
                    .active()
                    .and_then(|tab| tab.active_pane.as_deref())
                    != Some(pane_id.as_str())
                {
                    return;
                }
                this.ensure_remote_workspace(cx);
            });
        })
        .detach();
    }

    /// Open the login directory (`~`) as the first workspace of a freshly
    /// connected remote window. Connecting should land in a usable workspace;
    /// the folder picker is only a fallback when the directory cannot be
    /// resolved over SFTP.
    pub(super) fn open_remote_home_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(home) = self.remote.as_ref().map(|remote| remote.home.clone()) else {
            self.open_remote_workspace_modal(window, cx);
            return;
        };
        let Some(control) = self.remote_control() else {
            self.open_remote_workspace_modal(window, cx);
            return;
        };
        self.remote_home_generation = self.remote_home_generation.wrapping_add(1);
        let generation = self.remote_home_generation;
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = canonical_remote_dir(&control, &home)
                .await
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(result).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                // The user may have picked a folder while this SFTP probe was
                // in flight; never create the unrequested home workspace then.
                if this.remote_home_generation != generation {
                    return;
                }
                match result {
                    Ok(root) => this.adopt_remote_workspace(root, window, cx),
                    Err(error) => {
                        // Let the user pick another folder instead of leaving
                        // the window with no workspace and no explanation.
                        this.open_remote_workspace_modal(window, cx);
                        this.workspace_error = Some(error);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn open_remote_workspace_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.remote.is_none() {
            self.error = Some(
                self.tr(
                    "Reconnect this host before adding a workspace.",
                    "请先重新连接该主机，再添加工作区。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let home = self
            .remote
            .as_ref()
            .map(|remote| remote.home.clone())
            .unwrap_or_else(|| "/".to_string());
        let base = self.remote_root_string().unwrap_or(home);
        let initial = if base.ends_with('/') {
            base
        } else {
            format!("{base}/")
        };
        let input = cx.new(|cx| TextField::new(initial, "/home/user/project", false, cx));
        let focus = input.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        self.workspace_input = Some(input);
        self.workspace_error = None;
        self.reset_remote_picker();
        self.sync_remote_workspace_picker(cx);
        cx.notify();
    }

    /// Poll the dialog's text field from `render`, and list the parent
    /// directory once per edit. This keeps the text field itself free of a
    /// callbacks API while still giving VS Code-style suggestions.
    pub(super) fn sync_remote_workspace_picker(&mut self, cx: &mut Context<Self>) {
        if !self.is_remote() {
            return;
        }
        let Some(input) = self.workspace_input.clone() else {
            if !self.remote_picker.query.is_empty()
                || !self.remote_picker.dirs.is_empty()
                || self.remote_picker.error.is_some()
                || self.remote_picker.validating
            {
                self.reset_remote_picker();
            }
            return;
        };
        let query = input.read(cx).value().to_string();
        if query == self.remote_picker.query {
            return;
        }
        self.remote_picker.query = query.clone();
        self.remote_picker.error = None;
        self.remote_picker.generation = self.remote_picker.generation.wrapping_add(1);
        let generation = self.remote_picker.generation;
        let home = self
            .remote
            .as_ref()
            .map(|remote| remote.home.clone())
            .unwrap_or_default();
        let Some((parent, prefix)) = split_remote_query(&query, &home) else {
            self.remote_picker.dirs.clear();
            self.remote_picker.loading = false;
            cx.notify();
            return;
        };
        let Some(control) = self.remote_control() else {
            self.remote_picker.dirs.clear();
            self.remote_picker.loading = false;
            self.remote_picker.error = Some(
                self.tr("No active SSH connection.", "没有活动的 SSH 连接。")
                    .to_string(),
            );
            cx.notify();
            return;
        };
        self.remote_picker.dirs.clear();
        self.remote_picker.loading = true;
        cx.spawn(async move |this, cx| {
            // Typing quickly must not cost one SFTP round trip per keystroke:
            // wait for a short pause, then list only the final query. A newer
            // keystroke bumps the generation and this task bails out.
            cx.background_executor()
                .timer(Duration::from_millis(160))
                .await;
            let Ok(still_current) = this.update(cx, |this, _| {
                this.remote_picker.generation == generation && this.workspace_input.is_some()
            }) else {
                return;
            };
            if !still_current {
                return;
            }
            let (tx, rx) = async_channel::bounded(1);
            runtime::runtime().spawn(async move {
                let result = list_remote_dirs(&control, &parent).await;
                let _ = tx.send(result).await;
            });
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.remote_picker.generation != generation || this.workspace_input.is_none() {
                    return;
                }
                this.remote_picker.loading = false;
                match result {
                    Ok(dirs) => {
                        let needle = prefix.to_lowercase();
                        this.remote_picker.dirs = dirs
                            .into_iter()
                            .filter(|dir| {
                                needle.is_empty() || dir.name.to_lowercase().starts_with(&needle)
                            })
                            .take(12)
                            .collect();
                    }
                    Err(error) => {
                        this.remote_picker.dirs.clear();
                        this.remote_picker.error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// A suggestion click completes the typed path and lists its children.
    pub(super) fn pick_remote_dir(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.workspace_input.clone() else {
            return;
        };
        let next = if path.ends_with('/') {
            path.to_string()
        } else {
            format!("{path}/")
        };
        input.update(cx, |field, cx| field.set_value(next, cx));
        self.remote_picker.query = String::new();
        self.remote_picker.generation = self.remote_picker.generation.wrapping_add(1);
        self.sync_remote_workspace_picker(cx);
        let focus = input.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn commit_remote_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.remote_picker.validating {
            return;
        }
        let Some(input) = self.workspace_input.clone() else {
            return;
        };
        let raw = input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            self.workspace_error = Some(
                self.tr("Enter a remote folder path.", "请输入远程目录路径。")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let home = self
            .remote
            .as_ref()
            .map(|remote| remote.home.clone())
            .unwrap_or_default();
        let path = expand_remote_tilde(&raw, &home);
        if !path.starts_with('/') {
            self.workspace_error = Some(
                self.tr(
                    "The remote path must be absolute (start with /).",
                    "远程路径必须是绝对路径（以 / 开头）。",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let Some(control) = self.remote_control() else {
            self.workspace_error = Some(
                self.tr("No active SSH connection.", "没有活动的 SSH 连接。")
                    .to_string(),
            );
            cx.notify();
            return;
        };
        // The user chose a folder explicitly: cancel any automatic home
        // adoption that is still waiting for its SFTP probe.
        self.remote_home_generation = self.remote_home_generation.wrapping_add(1);
        self.remote_picker.validating = true;
        self.workspace_error = None;
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = canonical_remote_dir(&control, &path)
                .await
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(result).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.remote_picker.validating = false;
                if this.workspace_input.is_none() {
                    this.reset_remote_picker();
                    return;
                }
                match result {
                    Ok(root) => this.adopt_remote_workspace(root, window, cx),
                    Err(error) => {
                        this.workspace_error = Some(error);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn adopt_remote_workspace(
        &mut self,
        root: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Any adoption finishes the automatic-startup phase.
        self.remote_home_generation = self.remote_home_generation.wrapping_add(1);
        let previous = self.workspaces.active_id().map(str::to_string);
        let pane_root = root.clone();
        let workspace = match self.workspaces.add_remote(root) {
            Ok(workspace) => workspace,
            Err(error) => {
                self.workspace_error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        // Reuse the shell that opened the window for the first folder instead
        // of authenticating a second connection.
        self.install_pending_remote_session(&workspace.id, &pane_root, cx);
        if let Some(previous) = previous {
            self.workspaces.activate(&previous);
        }
        self.workspace_input = None;
        self.workspace_error = None;
        self.reset_remote_picker();
        self.attach_new_workspace_to_group(&workspace.id, cx);
        self.switch_workspace(&workspace.id, window, cx);
        // When the new workspace is already the active one, `switch_workspace`
        // takes its "same workspace" early return and skips persistence. Save
        // the new workspace explicitly so it survives closing the window.
        self.persist_state();
        self.persist_layouts(cx);
    }

    /// Full-screen loading state for the launch-time remote reconnect.
    pub(super) fn startup_remote_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(startup) = &self.startup_remote else {
            return div().into_any_element();
        };
        let label = if startup.port == 22 {
            format!("{}@{}", startup.user, startup.host)
        } else {
            format!("{}@{}:{}", startup.user, startup.host, startup.port)
        };
        let panel = div()
            .w(px(480.0))
            .rounded(px(self.theme.metrics().radius_md))
            .bg(rgba(self.theme.panel))
            .border_1()
            .border_color(rgba(self.theme.border_strong))
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_lg()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgba(self.theme.text))
                    .child(self.tr("Restoring remote session", "正在恢复远程会话")),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgba(self.theme.text_secondary))
                    .child(label),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgba(self.theme.muted))
                    .child(self.tr(
                        "Reconnecting with the saved credentials and reopening the last remote workspace.",
                        "正在使用已保存的凭据重新连接，并打开上次的远程工作区。",
                    )),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .pt_1()
                    .child(
                        kit::button(
                            div().id("cancel-remote-restore"),
                            &self.theme,
                            kit::ButtonKind::Secondary,
                            kit::ButtonSize::Dialog,
                        )
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.cancel_remote_restore(window, cx);
                            }))
                            .child(self.tr("Stay local", "留在本地")),
                    ),
            );

        kit::centered(kit::backdrop(&self.theme, true, self.enter_animation()))
            .child(kit::fade_body(panel, self.enter_animation()))
            .into_any_element()
    }

    pub(super) fn remote_picker_section(&self, cx: &mut Context<Self>) -> AnyElement {
        if !self.is_remote() {
            return div().into_any_element();
        }
        let mut suggestions = Vec::new();
        for dir in &self.remote_picker.dirs {
            let path = dir.path.clone();
            let name = dir.name.clone();
            let full = format!("{path}/");
            suggestions.push(
                kit::row(
                    div().id(SharedString::from(format!("remote-dir-{path}"))),
                    &self.theme,
                    kit::RowProps::list(),
                )
                .mx_1()
                .rounded(px(self.theme.metrics().radius_sm))
                .gap_2()
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.pick_remote_dir(&path, window, cx);
                }))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(self.theme.accent))
                        .child("▸"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_sm()
                        .text_color(rgba(self.theme.text))
                        .child(name),
                )
                .child(
                    div()
                        .max_w(px(300.0))
                        .truncate()
                        .text_xs()
                        .text_color(rgba(self.theme.dim))
                        .child(full),
                )
                .into_any_element(),
            );
        }

        let status = if self.remote_picker.validating {
            Some(
                self.tr("Checking the remote folder…", "正在检查远程目录…")
                    .to_string(),
            )
        } else if self.remote_picker.loading {
            Some(self.tr("Looking up folders…", "正在读取目录…").to_string())
        } else if let Some(error) = &self.remote_picker.error {
            Some(error.clone())
        } else if suggestions.is_empty() && !self.remote_picker.query.trim().is_empty() {
            Some(
                self.tr(
                    "No subfolders match; Add still checks the typed path.",
                    "没有匹配的子目录；仍可直接添加输入的路径。",
                )
                .to_string(),
            )
        } else {
            None
        };

        div()
            .id("remote-workspace-picker")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(190.0))
            .overflow_y_scroll()
            .children(suggestions)
            .when_some(status, |this, status| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(rgba(if self.remote_picker.error.is_some() {
                            self.theme.danger_text
                        } else {
                            self.theme.dim
                        }))
                        .child(status),
                )
            })
            .into_any_element()
    }

    pub(super) fn remote_workspace_recent_section(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(remote) = &self.remote else {
            return div().into_any_element();
        };
        let mut rows = Vec::new();
        for entry in self.connections.recent_entries() {
            let RecentEntry::Ssh {
                user,
                host,
                port,
                path,
                ..
            } = entry
            else {
                continue;
            };
            if user != &remote.user
                || !host.eq_ignore_ascii_case(&remote.host)
                || *port != remote.port
                || path.is_empty()
            {
                continue;
            }
            let path = path.clone();
            let drill = format!("{path}/");
            rows.push(
                kit::row(
                    div().id(SharedString::from(format!("remote-recent-{path}"))),
                    &self.theme,
                    kit::RowProps::list(),
                )
                .mx_1()
                .rounded(px(self.theme.metrics().radius_sm))
                .gap_2()
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.pick_remote_dir(&drill, window, cx);
                }))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgba(self.theme.muted))
                        .child("↺"),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_sm()
                        .text_color(rgba(self.theme.text_secondary))
                        .child(path),
                )
                .into_any_element(),
            );
            if rows.len() >= 6 {
                break;
            }
        }
        if rows.is_empty() {
            return div().into_any_element();
        }
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(rgba(self.theme.faint))
                    .child(self.tr("RECENT ON THIS HOST", "此主机最近目录")),
            )
            .children(rows)
            .into_any_element()
    }
}

/// Split the typed text into `(parent to list, name prefix to match)`.
fn split_remote_query(query: &str, home: &str) -> Option<(String, String)> {
    let text = expand_remote_tilde(query.trim(), home);
    if !text.starts_with('/') {
        return None;
    }
    if text.ends_with('/') {
        // `//` (or `///`) normalizes to the root, not to an empty parent.
        let trimmed = text.trim_end_matches('/');
        let parent = if trimmed.is_empty() {
            "/".to_string()
        } else {
            trimmed.to_string()
        };
        return Some((parent, String::new()));
    }
    match text.rsplit_once('/') {
        Some(("", name)) => Some(("/".to_string(), name.to_string())),
        Some((parent, name)) => Some((parent.to_string(), name.to_string())),
        None => None,
    }
}

fn expand_remote_tilde(query: &str, home: &str) -> String {
    if query == "~" {
        home.to_string()
    } else if let Some(rest) = query.strip_prefix("~/") {
        format!("{}/{}", home.trim_end_matches('/'), rest)
    } else {
        query.to_string()
    }
}

/// Result text used when the user closes a pane whose connection is still
/// opening. The error branch drops it instead of showing it, so it only ever
/// reaches the log.
const CONNECTION_CANCELLED: &str = "SSH connection cancelled.";

/// Lets the UI abort a connection that has not landed yet.
///
/// The handle lives in `CobDeckApp::pending_connections` beside the reserved
/// pane id. Sending (or dropping the handle) makes the connection task drop
/// the `russh` handshake future, which closes its socket immediately; on a
/// heavily loaded server the handshake can otherwise stay in "connecting…"
/// until the connection timeout.
pub(super) struct PendingConnection {
    cancel: async_channel::Sender<()>,
}

impl PendingConnection {
    /// The handle plus the receiver the connection task waits on.
    fn new() -> (Self, async_channel::Receiver<()>) {
        let (cancel, cancel_rx) = async_channel::bounded(1);
        (Self { cancel }, cancel_rx)
    }

    fn cancel(&self) {
        // A bounded(1) channel carries one signal; `try_send` never blocks the
        // click handler whether or not the task already consumed it.
        let _ = self.cancel.try_send(());
    }
}

/// Open one SSH session off the frame thread and hand the result back through
/// a bounded channel. Callers that need extra work (a split's cwd probe) can
/// run it concurrently and await both. A `cancel` receiver aborts the
/// handshake when the reserved pane closes.
fn connect_remote_session(
    mut config: SshConfig,
    cancel: Option<async_channel::Receiver<()>>,
) -> async_channel::Receiver<Result<SshSession, String>> {
    let (tx, rx) = async_channel::bounded(1);
    runtime::runtime().spawn(async move {
        config.resolve_alias();
        let started = Instant::now();
        let connecting = async {
            match tokio::time::timeout(SSH_CONNECT_TIMEOUT, cob_ssh::connect_session(config)).await
            {
                Ok(Ok(session)) => Ok(session),
                Ok(Err(error)) => Err(format!("{error:#}")),
                Err(_) => Err("SSH connection timed out.".to_string()),
            }
        };
        let result = match cancel {
            // `recv` also resolves when the handle is dropped, so forgetting
            // an unfinished connection (window or host gone) aborts it too.
            Some(cancel) => tokio::select! {
                _ = cancel.recv() => Err(CONNECTION_CANCELLED.to_string()),
                result = connecting => result,
            },
            None => connecting.await,
        };
        match &result {
            Ok(_) => log::info!("remote connection opened in {:?}", started.elapsed()),
            Err(error) if error.as_str() == CONNECTION_CANCELLED => {
                log::info!("remote connection cancelled after {:?}", started.elapsed())
            }
            Err(error) => log::warn!(
                "remote connection failed in {:?}: {error}",
                started.elapsed()
            ),
        }
        let _ = tx.send(result).await;
    });
    rx
}

/// Collect the leaves of a stored space that a remote window can replay.
///
/// A pane that was still connecting when the layout was snapshotted has no
/// config entry; it is restored as a remote pane at the workspace root. A
/// local pane is refused: local and SSH panes never share a window.
fn restored_remote_leaves(stored: &StoredSpace) -> Option<Vec<StoredRemoteLeaf>> {
    if stored.layout.tabs.is_empty() {
        return None;
    }
    let mut leaves = Vec::new();
    for tab in &stored.layout.tabs {
        for pane_id in tab.leaves() {
            let config = stored.panes.get(pane_id);
            if config.is_some_and(|pane| pane.local) {
                return None;
            }
            let title = config.map(|pane| pane.title.clone()).unwrap_or_default();
            let start_dir = config
                .and_then(|pane| pane.cwd.as_ref())
                .and_then(|cwd| cwd.to_str())
                .filter(|dir| dir.starts_with('/') && !dir.contains(['\0', '\n', '\r']))
                .map(str::to_string);
            leaves.push(StoredRemoteLeaf {
                tab_id: tab.id.clone(),
                pane_id: pane_id.to_string(),
                title,
                start_dir,
            });
        }
    }
    (!leaves.is_empty()).then_some(leaves)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_queries_split_into_parent_and_prefix() {
        assert_eq!(
            split_remote_query("/home/dev/", "/home/dev"),
            Some(("/home/dev".to_string(), String::new()))
        );
        assert_eq!(
            split_remote_query("/home/dev", "/home/dev"),
            Some(("/home".to_string(), "dev".to_string()))
        );
        assert_eq!(
            split_remote_query("/", "/home/dev"),
            Some(("/".to_string(), String::new()))
        );
        // The root must stay selectable when the user types redundant slashes.
        assert_eq!(
            split_remote_query("//", "/home/dev"),
            Some(("/".to_string(), String::new()))
        );
        assert_eq!(
            split_remote_query("///", "/home/dev"),
            Some(("/".to_string(), String::new()))
        );
        assert_eq!(
            split_remote_query("~/work", "/home/dev"),
            Some(("/home/dev".to_string(), "work".to_string()))
        );
        assert_eq!(split_remote_query("relative", "/home/dev"), None);
        assert_eq!(split_remote_query("", "/home/dev"), None);
    }

    #[test]
    fn tilde_expands_only_as_a_path_prefix() {
        assert_eq!(expand_remote_tilde("~", "/home/dev"), "/home/dev");
        assert_eq!(expand_remote_tilde("~/src", "/home/dev"), "/home/dev/src");
        assert_eq!(expand_remote_tilde("~user/src", "/home/dev"), "~user/src");
        assert_eq!(expand_remote_tilde("/srv", "/home/dev"), "/srv");
    }

    #[test]
    fn shell_basename_strips_paths_and_login_dashes() {
        assert_eq!(shell_basename("/bin/bash"), "bash");
        assert_eq!(shell_basename("/usr/bin/fish"), "fish");
        assert_eq!(shell_basename("-zsh"), "zsh");
        assert_eq!(shell_basename("bash"), "bash");
        assert_eq!(shell_basename(""), "sh");
    }

    fn stored_space(panes: &[(&str, bool, Option<&str>)]) -> StoredSpace {
        let mut layout = Layout::new();
        let mut stored_panes = HashMap::new();
        for (index, &(pane_id, local, cwd)) in panes.iter().enumerate() {
            layout.add_tab(TabLayout::new(
                format!("t-{index}"),
                format!("{}", index + 1),
                pane_id.to_string(),
            ));
            stored_panes.insert(
                pane_id.to_string(),
                StoredPane {
                    title: format!("title-{pane_id}"),
                    local,
                    cwd: cwd.map(PathBuf::from),
                    program: None,
                    args: Vec::new(),
                    ssh: None,
                },
            );
        }
        StoredSpace {
            layout,
            panes: stored_panes,
        }
    }

    #[test]
    fn stored_remote_leaves_keep_order_titles_and_start_dirs() {
        let stored = stored_space(&[
            ("p1", false, Some("/srv/app")),
            ("p2", false, Some("not/absolute")),
        ]);
        let leaves = restored_remote_leaves(&stored).expect("remote layout");
        assert_eq!(leaves.len(), 2);
        assert_eq!(leaves[0].pane_id, "p1");
        assert_eq!(leaves[0].tab_id, "t-0");
        assert_eq!(leaves[0].title, "title-p1");
        assert_eq!(leaves[0].start_dir.as_deref(), Some("/srv/app"));
        assert_eq!(leaves[1].pane_id, "p2");
        // A relative path is not a remote working directory.
        assert_eq!(leaves[1].start_dir, None);
    }

    #[test]
    fn stored_remote_leaves_refuse_a_local_pane() {
        let stored = stored_space(&[("p1", false, None), ("p2", true, None)]);
        assert!(restored_remote_leaves(&stored).is_none());
    }

    #[test]
    fn stored_remote_leaves_treat_a_missing_config_as_remote() {
        let mut stored = stored_space(&[("p1", false, None)]);
        stored.panes.clear();
        let leaves = restored_remote_leaves(&stored).expect("the layout still restores");
        assert_eq!(leaves.len(), 1);
        assert_eq!(leaves[0].pane_id, "p1");
        assert_eq!(leaves[0].title, "");
        assert_eq!(leaves[0].start_dir, None);
    }

    #[test]
    fn stored_remote_leaves_need_at_least_one_pane() {
        let stored = StoredSpace::default();
        assert!(restored_remote_leaves(&stored).is_none());
    }

    #[test]
    fn only_a_remote_window_can_take_another_host() {
        // A local window always opens a new remote window, even with the
        // setting on.
        assert!(!joins_current_remote_window(false, true, true));
        assert!(!joins_current_remote_window(false, false, false));
        // In a remote window the setting decides, except that reconnecting a
        // host the window already lists always joins it.
        assert!(joins_current_remote_window(true, true, false));
        assert!(joins_current_remote_window(true, false, true));
        assert!(!joins_current_remote_window(true, false, false));
    }
}
