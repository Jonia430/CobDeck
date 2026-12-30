//! Terminal lifecycle, Server connection and restoration of pending or deferred panes.

use super::{
    DeckApp, PaneItem, PaneKind, SearchTrigger, Space, cache_remote_image, session_tree,
    unix_now_secs,
};
use crate::backend::Backend;
use crate::diff_pane::DiffPane;
use crate::editor::EditorPane;
use crate::i18n::tr_args;
use crate::layout_store::{PaneKind as PersistedPaneKind, PaneRecord};
use crate::palette::terminal_palette;
use crate::prefs;
use crate::prefs::Prefs;
use crate::remote::RemoteWindow;
use crate::server_backend::ServerFs;
use crate::server_session::{ServerSessionKey, ServerSessionRegistry, ServerSessionScope};
use crate::terminal_pane::{PaneEvent, TerminalPane};
use cob_layout::Layout;
use cob_server_client::Client;
use cob_ssh::{SshConfig, SshControl};
use gpui_kit::assets::IconName;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// A restored remote editor or diff waiting for the workspace's Server backend
/// (and, for editors, its asynchronous file read). The full [`PaneRecord`] is
/// kept so a layout write while the pane is still pending cannot drop its kind
/// or path and turn the tab into a terminal on the next restore.
pub(super) enum PendingRemotePane {
    Chat(PaneRecord),
    Editor(PaneRecord),
    Diff(PaneRecord),
    Comparison(PaneRecord),
}

impl PendingRemotePane {
    pub(super) fn record(&self) -> &PaneRecord {
        match self {
            Self::Chat(record)
            | Self::Editor(record)
            | Self::Diff(record)
            | Self::Comparison(record) => record,
        }
    }

    pub(super) fn icon(&self) -> IconName {
        match self {
            Self::Chat(_) => IconName::Bot,
            Self::Editor(_) => IconName::FileText,
            Self::Diff(_) | Self::Comparison(_) => IconName::GitBranch,
        }
    }
}

#[derive(Clone)]
enum RemotePaneBackend {
    /// Backend resolution is still in flight; the pane waits on its
    /// connecting placeholder until the workspace backend is known.
    Pending,
    /// Server authority: create/attach projected sessions on this shared
    /// handshaken client.
    Server(Arc<Client>),
}

enum RemoteConnection {
    Deployed(Arc<Client>),
    Opened(ServerFs),
}

#[derive(Clone)]
pub(super) enum RemoteBackendError {
    Deployment(SharedString),
    Workspace(SharedString),
}

impl RemoteBackendError {
    fn show(&self, pane: &mut TerminalPane, cx: &mut Context<TerminalPane>) {
        match self {
            Self::Deployment(error) => pane.deployment_failed(error, cx),
            Self::Workspace(error) => pane.workspace_failed(error.clone(), cx),
        }
    }
}

/// Everything a remote terminal needs to choose and drive its transport.
#[derive(Clone)]
pub(super) struct RemotePaneContext {
    config: SshConfig,
    control: SshControl,
    home: String,
    backend: RemotePaneBackend,
    workspace_id: String,
    registry: ServerSessionRegistry,
}

impl RemotePaneContext {
    pub(super) fn scope(&self, pane_id: &str) -> ServerSessionScope {
        ServerSessionScope {
            registry: self.registry.clone(),
            key: ServerSessionKey {
                workspace_id: self.workspace_id.clone(),
                pane_id: pane_id.to_string(),
            },
        }
    }
}

impl DeckApp {
    /// Snapshot every live terminal pane's latest server resume state into
    /// the runtime registry before spaces are rebuilt or dropped.
    pub(super) fn capture_server_session_states(&mut self, cx: &mut Context<Self>) {
        let terminals: Vec<Entity<TerminalPane>> = self
            .host
            .spaces
            .values()
            .chain(
                self.hosts
                    .values()
                    .flat_map(|slot| slot.state.spaces.values()),
            )
            .flat_map(|space| space.panes.values())
            .filter_map(PaneItem::terminal)
            .cloned()
            .collect();
        for terminal in terminals {
            terminal.update(cx, |pane, _| pane.capture_server_session_state());
        }
    }

    /// Stop every local and remote pane owned by this window.
    ///
    /// Closing a native window must not depend on GPUI releasing the root view
    /// and all child entities before Rust destructors can send the PTY kill.
    /// The process can otherwise remain alive without a window and keep every
    /// Codex/OpenConsole tree running.
    pub(super) fn finish_local_writes(&mut self) -> impl std::future::Future<Output = ()> + use<> {
        let barrier = self
            .host
            .tree
            .as_mut()
            .and_then(session_tree::Tree::finish_local)
            .or_else(|| {
                self.hosts
                    .get_mut("local")?
                    .state
                    .tree
                    .as_mut()?
                    .finish_local()
            });
        async move {
            if let Some(ack) = barrier
                && ack.recv().await.is_err()
            {
                log::warn!("local connection closed during layout save");
            }
        }
    }

    pub(super) fn kill_all_sessions(&mut self, cx: &mut Context<Self>) {
        // The active workspace was in use until the window closed, so its idle
        // retention clock starts now; closed/background workspaces keep theirs.
        let active_ws = self.host.active_ws.clone();
        if !active_ws.is_empty()
            && self
                .host
                .workspaces
                .touch_opened(&active_ws, unix_now_secs())
        {
            self.save_workspaces();
        }
        // Every close and quit path passes here; a debounced workspace switch
        // must still reach `workspaces.json`.
        if self.workspace_save_pending {
            self.save_workspaces();
        }
        // Persist server session identities before handles drop and sessions
        // detach, so a normal window close stays re-attachable after restart.
        self.persist_layouts(cx);
        self.cancel_search();
        self.stop_server_events();
        let terminals: Vec<Entity<TerminalPane>> = self
            .host
            .spaces
            .values()
            .chain(
                self.hosts
                    .values()
                    .flat_map(|slot| slot.state.spaces.values()),
            )
            .flat_map(|space| space.panes.values())
            .filter_map(PaneItem::terminal)
            .cloned()
            .collect();
        for terminal in terminals {
            terminal.update(cx, |terminal, cx| terminal.kill(cx));
        }

        self.host.spaces.clear();
        self.host.remote = None;
        for slot in self.hosts.values_mut() {
            slot.state.kill_sessions();
        }
        // Every space is gone; drop every cached Dock so their panels cannot
        // pin killed terminal/editor entities while the window tears down.
        self.pane_docks.clear();
    }
}

impl DeckApp {
    /// Explicitly close server sessions that have no live pane handle (for
    /// example a reclaimed persisted session or a removed deferred pane).
    pub(super) fn close_server_sessions_by_id(&self, ids: Vec<String>) {
        if let Some(client) = self.server_client() {
            Self::close_client_sessions(Some(client), ids);
        } else {
            self.close_server_sessions_on(self.host.remote.as_ref(), ids);
        }
    }

    fn close_client_sessions(client: Option<Arc<Client>>, ids: Vec<String>) {
        if !ids.is_empty()
            && let Some(client) = client
        {
            crate::runtime::runtime().spawn(async move {
                for session_id in ids {
                    if let Err(error) = client.session_close(&session_id).await {
                        log::warn!("closing session {session_id}: {error}");
                    }
                }
            });
        }
    }

    fn close_server_sessions_on(&self, remote: Option<&RemoteWindow>, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let Some(remote) = remote.cloned() else {
            log::warn!(
                "1.0 remote: no connected host to close {} reclaimed session(s)",
                ids.len()
            );
            return;
        };
        crate::runtime::runtime().spawn(async move {
            match crate::remote_server::connect_server_client(&remote.control, &remote.home).await {
                Ok(client) => {
                    for session_id in ids {
                        match client.session_close(&session_id).await {
                            Ok(_) => {
                                log::info!("1.0 remote: closed reclaimed session {session_id}")
                            }
                            Err(error) => log::warn!(
                                "1.0 remote: closing reclaimed session {session_id} failed: {error}"
                            ),
                        }
                    }
                }
                Err(error) => log::warn!(
                    "1.0 remote: cannot close reclaimed sessions after reconnect: {error:#}"
                ),
            }
        });
    }

    /// Every terminal pane in the active workspace, across all its tabs.
    pub(super) fn terminals_in_active_workspace(&self, _cx: &App) -> Vec<Entity<TerminalPane>> {
        self.current_space()
            .map(|space| {
                space
                    .panes
                    .values()
                    .filter_map(PaneItem::terminal)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn remote_backend_failed(
        &mut self,
        id: &str,
        failure: RemoteBackendError,
        cx: &mut Context<Self>,
    ) {
        if let Some(space) = self.host.spaces.get_mut(id) {
            space.backend_connecting = false;
            for pane in pending_remote_terminals(space) {
                pane.update(cx, |pane, cx| failure.show(pane, cx));
            }
            space.remote_backend_error = Some(failure);
            cx.notify();
        }
    }

    /// Resolve the workspace's Server backend and load the FILES root.
    pub(super) fn connect_server_backend(
        &mut self,
        ws_id: String,
        root: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let remote = self.host.remote.clone();
        if self.is_remote() && !self.remote_connected() {
            return;
        }
        let client = self.server_client();
        if client.is_none() && remote.is_none() {
            self.connect_local_server(&ws_id, window, cx);
            return;
        }
        if client.is_some()
            && self
                .host
                .tree
                .as_ref()
                .is_some_and(|tree| tree.awaiting(&ws_id))
        {
            return;
        }
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        if space.backend_connecting {
            return;
        }
        if let Some(backend) = &space.backend {
            if !backend.client().is_closed() {
                return;
            }
            space.backend = None;
        }
        space.backend_connecting = true;
        space.remote_backend_error = None;
        let bootstrap = client.is_none();
        let host_generation = self.host_generation;
        // Run the RPC on Tokio and share the authenticated host connection.
        let connect_root = root.clone();
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let connected = match client {
                // Read the tree before workspace.open can revive a detached
                // entry from the desktop cache.
                None => remote
                    .expect("SSH bootstrap")
                    .deploy_server()
                    .await
                    .map(RemoteConnection::Deployed)
                    .map_err(|error| format!("{error:#}")),
                Some(client) => ServerFs::open(client, &connect_root)
                    .await
                    .map(RemoteConnection::Opened)
                    .map_err(|error| error.to_string()),
            };
            let _ = tx.send(connected).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(connected) = rx.recv().await else {
                return;
            };
            let connected = match connected {
                Ok(result) => result,
                Err(error) => {
                    log::warn!("workspace {root}: Server backend unavailable: {error}");
                    let _ = this.update_in(cx, |this, window, cx| {
                        if this.host_generation != host_generation || !this.host.spaces.contains_key(&ws_id) {
                            return;
                        }
                        let pane_error: SharedString =
                            tr_args("连接失败：{error}", &[("error", error.clone())]).into();
                        let (failure, message) = if bootstrap {
                            (RemoteBackendError::Deployment(pane_error), tr_args(
                                "远程工作区 {root} 的文件服务暂不可用，SSH 终端仍可使用：{error}",
                                &[("root", root), ("error", error)],
                            ))
                        } else {
                            (RemoteBackendError::Workspace(pane_error), tr_args(
                                "无法打开工作区 {root}：{error}",
                                &[("root", root), ("error", error)],
                            ))
                        };
                        this.remote_backend_failed(&ws_id, failure, cx);
                        window.push_notification(Notification::warning(message), cx);
                    });
                    return;
                }
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                    return;
                };
                space.backend_connecting = false;
                let backend = match connected {
                    RemoteConnection::Opened(fs) => fs,
                    RemoteConnection::Deployed(client) => {
                        if let Some(remote) = this.host.remote.as_mut() {
                            remote.client = Some(client);
                        }
                        let active = this.host.active_ws.clone();
                        if active.is_empty() || !this.await_tree(&active, window, cx) {
                            this.connect_server_backend(ws_id, root, window, cx);
                        }
                        return;
                    }
                };
                let client = backend.client();
                // Dirty editors can outlive either transport. Rebinding keeps
                // the saved etag and undo stack; live backends ignore the call.
                if client.is_local() || space.panes.values().any(|item| item.is_dirty(cx)) {
                    for item in space.panes.values() {
                        if let Some(editor) = item.editor(cx).cloned() {
                            editor.update(cx, |editor, cx| editor.reconnect_backend(backend.clone(), cx));
                        }
                        if let Some(diff) = item.diff() {
                            diff.update(cx, |diff, _| diff.reconnect_backend(backend.clone()));
                        }
                        if let Some(chat) = item.chat() {
                            chat.update(cx, |chat, cx| chat.reconnect_backend(backend.clone(), cx));
                        }
                    }
                }
                space.backend = Some(backend);
                if !this.host.tree.as_ref().is_some_and(|tree| tree.deferred(&ws_id)) {
                    for pane in pending_remote_terminals(space) {
                        pane.update(cx, |pane, cx| pane.attach_server_backend(client.clone(), cx));
                    }
                }
                this.restore_pending_remote_panes(&ws_id, window, cx);
                if this.host.active_ws != ws_id {
                    cx.notify();
                    return;
                }
                if this.settings.open && this.host.active_ws == ws_id {
                    this.refresh_connection_status(cx);
                }
                this.restart_file_updates(window, cx);
                if this.tool_visible {
                    this.reload_files(window, cx);
                    this.refresh_git(cx);
                    this.start_search(SearchTrigger::Immediate, cx);
                } else {
                    this.refresh_tool_panels(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn restore_pending_remote_panes(
        &mut self,
        ws_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_generation = self.host_generation;
        let Some(space) = self.host.spaces.get_mut(ws_id) else {
            return;
        };
        let Some(backend) = space.backend.clone() else {
            return;
        };
        let pending = std::mem::take(&mut space.pending_remote_panes);
        let mut persist_now = true;
        for (pane_id, pending) in pending {
            if space.layout.pane_tab(&pane_id).is_none() {
                continue;
            }
            match pending {
                PendingRemotePane::Chat(record) => {
                    Self::install_chat(
                        space,
                        ws_id,
                        pane_id,
                        backend.clone(),
                        record.chat,
                        window,
                        cx,
                    );
                }
                PendingRemotePane::Diff(record) => {
                    let diff = if let Some(revision) = record.commit.clone() {
                        cx.new(|cx| DiffPane::new_commit(backend.clone(), revision, window, cx))
                    } else {
                        let path = record.path.clone().unwrap_or_default();
                        let orig_path = record.orig_path.clone();
                        let staged = record.staged.unwrap_or(false);
                        cx.new(|cx| {
                            DiffPane::new(backend.clone(), path, orig_path, staged, window, cx)
                        })
                    };
                    let title = diff.read(cx).title();
                    if let Some(tab_id) = space.layout.pane_tab(&pane_id).map(|tab| tab.id.clone())
                    {
                        space.layout.rename_tab(&tab_id, title.as_ref());
                    }
                    Self::install_diff(space, pane_id, diff, window, cx);
                }
                PendingRemotePane::Comparison(record) => {
                    let left_path = record.orig_path.clone().unwrap_or_default();
                    let right_path = record.path.clone().unwrap_or_default();
                    let diff = cx.new(|cx| {
                        DiffPane::new_comparison(backend.clone(), left_path, right_path, window, cx)
                    });
                    let title = diff.read(cx).title();
                    if let Some(tab_id) = space.layout.pane_tab(&pane_id).map(|tab| tab.id.clone())
                    {
                        space.layout.rename_tab(&tab_id, title.as_ref());
                    }
                    Self::install_diff(space, pane_id, diff, window, cx);
                }
                PendingRemotePane::Editor(record) => {
                    persist_now = false;
                    let path = record.path.clone().unwrap_or_default();
                    let external = record.external;
                    // Keep the record pending until the read settles: another
                    // layout write while the Server read is in flight must still
                    // describe this tab as a file, not a terminal.
                    space
                        .pending_remote_panes
                        .insert(pane_id.clone(), PendingRemotePane::Editor(record));
                    let ws_id = ws_id.to_string();
                    let pane_id_for_task = pane_id.clone();
                    let backend = backend.clone();
                    let path_for_task = path.clone();
                    let (tx, rx) = async_channel::bounded(1);
                    crate::runtime::runtime().spawn(async move {
                        let result = if external {
                            Backend::external_file(backend.client(), &path).await
                        } else {
                            backend
                                .read_file(&path)
                                .resolve()
                                .await
                                .map(|content| (backend, path, content))
                        };
                        let _ = tx.send(result).await;
                    });
                    cx.spawn_in(window, async move |this, cx| {
                        let Ok(mut result) = rx.recv().await else {
                            return;
                        };
                        if let Ok((fs, name, content)) = &mut result {
                            cache_remote_image(fs, name, content).await;
                        }
                        let _ = this.update_in(cx, |this, window, cx| {
                            if this.host_generation != host_generation {
                                return;
                            }
                            let remote = this.host.remote.clone();
                            let registry = this.host.server_sessions.clone();
                            let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                                return;
                            };
                            if space.layout.pane_tab(&pane_id_for_task).is_none() {
                                return;
                            }
                            match result {
                                Ok((fs, name, content)) => {
                                    space.pending_remote_panes.remove(&pane_id_for_task);
                                    let editor = cx.new(|cx| {
                                        if external {
                                            EditorPane::new_external(window, cx, &content, fs, name)
                                        } else {
                                            EditorPane::new(window, cx, &content, fs)
                                        }
                                    });
                                    editor.update(cx, |editor, cx| {
                                        editor.prefetch_remote_markdown_images(cx);
                                    });
                                    let title = editor.read(cx).title();
                                    let pane_id_for_install = pane_id_for_task.clone();
                                    Self::install_editor(
                                        space,
                                        pane_id_for_install,
                                        editor,
                                        window,
                                        cx,
                                    );
                                    if let Some(tab_id) = space
                                        .layout
                                        .tabs
                                        .iter()
                                        .find(|tab| tab.contains(&pane_id_for_task))
                                        .map(|tab| tab.id.clone())
                                    {
                                        space.layout.rename_tab(&tab_id, title.as_ref());
                                    }
                                }
                                Err(error) => {
                                    window.push_notification(
                                        Notification::error(tr_args(
                                            "无法恢复文件 {path}：{error}",
                                            &[
                                                ("path", path_for_task.to_string()),
                                                ("error", error.to_string()),
                                            ],
                                        )),
                                        cx,
                                    );
                                    if let Some(remote) = remote {
                                        let context = remote_pane_context_from(
                                            space, &remote, &registry, &ws_id,
                                        );
                                        space.pending_remote_panes.remove(&pane_id_for_task);
                                        let start = space.remote_root.clone();
                                        Self::install_remote_terminal(
                                            space,
                                            pane_id_for_task,
                                            context,
                                            start,
                                            window,
                                            cx,
                                        );
                                    } else if space
                                        .backend
                                        .as_ref()
                                        .is_some_and(|b| !b.client().is_closed())
                                    {
                                        space.pending_remote_panes.remove(&pane_id_for_task);
                                        Self::install_local_terminal(
                                            space,
                                            pane_id_for_task,
                                            space.root.clone(),
                                            window,
                                            cx,
                                        );
                                    }
                                }
                            }
                            this.sync_pane_visibility(cx);
                            this.persist_layouts(cx);
                            cx.notify();
                        });
                    })
                    .detach();
                }
            }
        }
        self.sync_pane_visibility(cx);
        if persist_now {
            self.persist_layouts(cx);
        }
        cx.notify();
    }

    pub(super) fn install_local_terminal(
        space: &mut Space,
        pane_id: String,
        cwd: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPane> {
        let line_timestamps = cx.global::<Prefs>().default_terminal_line_timestamps;
        Self::install_local_terminal_with_line_timestamps(
            space,
            pane_id,
            cwd,
            line_timestamps,
            window,
            cx,
        )
    }

    fn install_local_terminal_with_line_timestamps(
        space: &mut Space,
        pane_id: String,
        cwd: PathBuf,
        line_timestamps: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPane> {
        let palette = terminal_palette(cx);
        let font_size = px(prefs::terminal_size(cx));
        let pane_for_terminal = pane_id.clone();
        let pane = cx.new(|cx| {
            TerminalPane::new_local(
                cx,
                space.scope(&pane_for_terminal),
                space
                    .backend
                    .as_ref()
                    .map(Backend::client)
                    .filter(|c| !c.is_closed()),
                pane_for_terminal,
                cwd,
                font_size,
                palette,
                line_timestamps,
            )
        });
        Self::add_terminal_item(space, pane_id, pane.clone(), window, cx);
        pane
    }

    /// Create a projected session once the workspace backend is ready.
    pub(super) fn install_remote_terminal(
        space: &mut Space,
        pane_id: String,
        context: RemotePaneContext,
        start_dir: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPane> {
        let line_timestamps = cx.global::<Prefs>().default_terminal_line_timestamps;
        Self::install_remote_terminal_with_line_timestamps(
            space,
            pane_id,
            context,
            start_dir,
            line_timestamps,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn install_remote_terminal_with_line_timestamps(
        space: &mut Space,
        pane_id: String,
        context: RemotePaneContext,
        start_dir: Option<String>,
        line_timestamps: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPane> {
        let palette = terminal_palette(cx);
        let font_size = px(prefs::terminal_size(cx));
        let scope = context.scope(&pane_id);
        let RemotePaneContext {
            config,
            control,
            home,
            backend,
            ..
        } = context;
        let is_pending = matches!(backend, RemotePaneBackend::Pending);
        let backend_error = space.remote_backend_error.clone();
        let pane_for_terminal = pane_id.clone();
        let pane = cx.new(|cx| match backend {
            RemotePaneBackend::Server(client) => TerminalPane::new_server(
                cx,
                pane_for_terminal,
                config,
                control,
                start_dir,
                home,
                client,
                Some(scope),
                font_size,
                palette,
                line_timestamps,
            ),
            RemotePaneBackend::Pending => TerminalPane::new_remote_pending(
                cx,
                pane_for_terminal,
                config,
                control,
                start_dir,
                home,
                Some(scope),
                font_size,
                palette,
                line_timestamps,
            ),
        });
        Self::add_terminal_item(space, pane_id, pane.clone(), window, cx);
        if is_pending && let Some(error) = backend_error {
            pane.update(cx, |pane, cx| error.show(pane, cx));
        }
        pane
    }

    pub(super) fn is_current_terminal(&self, id: &str, pane: &Entity<TerminalPane>) -> bool {
        self.current_space()
            .and_then(|space| space.panes.get(id))
            .and_then(PaneItem::terminal)
            == Some(pane)
    }

    /// Pane ids repeat across hosts and workspaces. Check the actual emitter
    /// when GPUI runs the action, after any queued host or workspace change.
    pub(super) fn defer_terminal_action(
        id: &str,
        pane: &Entity<TerminalPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &str, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let id = id.to_owned();
        let pane = pane.clone();
        cx.defer_in(window, move |this, window, cx| {
            if this.is_current_terminal(&id, &pane) {
                action(this, &id, window, cx);
            }
        });
    }

    pub(super) fn add_terminal_item(
        space: &mut Space,
        pane_id: String,
        pane: Entity<TerminalPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_for_activation = pane_id.clone();
        let sub = cx.subscribe_in(
            &pane,
            window,
            move |this, pane, event: &PaneEvent, window, cx| match event {
                PaneEvent::Changed => cx.notify(),
                PaneEvent::Zoom(step) => {
                    let step = *step as f32;
                    cx.defer_in(window, move |this, _window, cx| {
                        this.zoom_terminal(step, cx);
                    });
                }
                PaneEvent::Activated => Self::defer_terminal_action(
                    &pane_for_activation,
                    pane,
                    window,
                    cx,
                    |this, pane_id, window, cx| {
                        let tab_id = this
                            .current_space()
                            .and_then(|space| space.layout.pane_tab(pane_id))
                            .map(|tab| tab.id.clone());
                        if let Some(tab_id) = tab_id {
                            this.activate_pane(&tab_id, pane_id, window, cx);
                        }
                    },
                ),
                PaneEvent::Connected => Self::defer_terminal_action(
                    &pane_for_activation,
                    pane,
                    window,
                    cx,
                    Self::focus_connected_terminal,
                ),
                PaneEvent::ReconnectRequested => Self::defer_terminal_action(
                    &pane_for_activation,
                    pane,
                    window,
                    cx,
                    |this, pane_id, window, cx| {
                        let tab_id = this
                            .current_space()
                            .and_then(|space| space.layout.pane_tab(pane_id))
                            .map(|tab| tab.id.clone());
                        if let (Some(host_id), Some(tab_id)) = (this.active_host_id(), tab_id) {
                            this.request_deferred_activation(
                                host_id,
                                this.host.active_ws.clone(),
                                &tab_id,
                                pane_id,
                                window,
                                cx,
                            );
                        }
                    },
                ),
                PaneEvent::BackendRetryRequested => Self::defer_terminal_action(
                    &pane_for_activation,
                    pane,
                    window,
                    cx,
                    |this, pane_id, window, cx| {
                        let workspace_id = this.host.active_ws.clone();
                        let Some(root) = this
                            .current_space()
                            .filter(|space| space.layout.pane_tab(pane_id).is_some())
                            .map(Space::root_display)
                        else {
                            return;
                        };
                        if let Some(space) = this.host.spaces.get_mut(&workspace_id) {
                            space.backend_connecting = false;
                            space.remote_backend_error = None;
                        }
                        if !this.await_tree(&workspace_id, window, cx) {
                            this.connect_server_backend(workspace_id, root, window, cx);
                        }
                    },
                ),
                PaneEvent::ServerSessionChanged => {
                    cx.defer_in(window, |this, _window, cx| {
                        this.persist_layouts(cx);
                    });
                }
                // A turn finished somewhere the user is not looking. A
                // visible pane is acknowledged by the visibility sync and by
                // the pane itself, so it never notifies.
                PaneEvent::Finished { agent } => {
                    // Notify only when the result is not in front of the
                    // user: a background tab, a hidden workspace or an
                    // inactive window.
                    let looking = this.is_current_terminal(&pane_for_activation, pane)
                        && this.pane_is_visible(&pane_for_activation)
                        && window.is_window_active();
                    if !looking && cx.global::<Prefs>().agent_notifications {
                        window.push_notification(
                            Notification::info(tr_args(
                                "{agent} 已完成",
                                &[("agent", agent.to_string())],
                            )),
                            cx,
                        );
                    }
                    cx.notify();
                }
            },
        );
        space.panes.insert(
            pane_id,
            PaneItem {
                kind: PaneKind::Terminal(pane),
                _sub: Some(sub),
            },
        );
    }

    pub(super) fn restore_deferred_remote_terminal(
        &mut self,
        pane_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(remote) = self
            .host
            .remote
            .as_ref()
            .filter(|remote| remote.control.is_connected_now())
            .cloned()
        else {
            // Keep the deferred record while the host is down so a later
            // reconnect can still activate it; never bind it to a dead pool.
            return false;
        };
        let registry = self.host.server_sessions.clone();
        let workspace_id = self.host.active_ws.clone();
        let Some(space) = self.host.spaces.get_mut(&workspace_id) else {
            return false;
        };
        if space.panes.contains_key(pane_id) {
            return false;
        }
        let Some(record) = take_deferred_remote_terminal(
            &mut space.deferred_remote_terminals,
            &space.layout,
            pane_id,
        ) else {
            return false;
        };
        let context = remote_pane_context_from(space, &remote, &registry, &workspace_id);
        master_record_restore(
            space,
            &workspace_id,
            pane_id,
            record,
            Some(context),
            window,
            cx,
        );
        self.reconcile_marks(cx);
        self.persist_layouts(cx);
        cx.notify();
        true
    }
}

pub(super) fn should_defer_remote_terminal(remote_connected: bool, record: &PaneRecord) -> bool {
    remote_connected && record.kind == PersistedPaneKind::Terminal
}

/// The placeholder title prefers the saved `PaneRecord::title`; only an empty
/// saved title falls back to the caller's label.
pub(super) fn deferred_remote_title(
    record: &PaneRecord,
    fallback: impl FnOnce() -> SharedString,
) -> SharedString {
    if record.title.is_empty() {
        fallback()
    } else {
        SharedString::from(record.title.clone())
    }
}

pub(super) fn take_deferred_remote_terminal(
    deferred: &mut HashMap<String, PaneRecord>,
    layout: &Layout,
    pane_id: &str,
) -> Option<PaneRecord> {
    if !layout
        .tabs
        .iter()
        .any(|tab| tab.leaves().contains(&pane_id))
    {
        deferred.remove(pane_id);
        return None;
    }
    deferred.remove(pane_id)
}

pub(super) fn remote_pane_context_from(
    space: &Space,
    remote: &RemoteWindow,
    registry: &ServerSessionRegistry,
    workspace_id: &str,
) -> RemotePaneContext {
    let backend = match &space.backend {
        Some(fs) if !fs.client().is_closed() => RemotePaneBackend::Server(fs.client()),
        _ => RemotePaneBackend::Pending,
    };
    RemotePaneContext {
        config: remote.config.clone(),
        control: remote.control.clone(),
        home: remote.home.clone(),
        backend,
        workspace_id: workspace_id.to_string(),
        registry: registry.clone(),
    }
}

pub(super) fn pending_remote_terminals(space: &Space) -> Vec<Entity<TerminalPane>> {
    space
        .panes
        .values()
        .filter_map(PaneItem::terminal)
        .cloned()
        .collect()
}

pub(super) fn master_record_restore(
    space: &mut Space,
    workspace_id: &str,
    pane_id: &str,
    record: PaneRecord,
    remote: Option<RemotePaneContext>,
    window: &mut Window,
    cx: &mut Context<DeckApp>,
) {
    let show_line_timestamps = record.show_line_timestamps;
    if record.kind == PersistedPaneKind::Chat {
        if let Some(backend) = space.backend.clone() {
            DeckApp::install_chat(
                space,
                workspace_id,
                pane_id.to_owned(),
                backend,
                record.chat,
                window,
                cx,
            );
        } else {
            space
                .pending_remote_panes
                .insert(pane_id.to_owned(), PendingRemotePane::Chat(record));
        }
        return;
    }
    match record.kind {
        PersistedPaneKind::Editor if record.path.is_some() => {
            space
                .pending_remote_panes
                .insert(pane_id.to_string(), PendingRemotePane::Editor(record));
            return;
        }
        PersistedPaneKind::Diff
            if record.comparison && record.path.is_some() && record.orig_path.is_some() =>
        {
            space
                .pending_remote_panes
                .insert(pane_id.to_string(), PendingRemotePane::Comparison(record));
            return;
        }
        PersistedPaneKind::Diff if record.commit.is_some() => {
            space
                .pending_remote_panes
                .insert(pane_id.to_string(), PendingRemotePane::Diff(record));
            return;
        }
        PersistedPaneKind::Diff if record.path.is_some() => {
            space
                .pending_remote_panes
                .insert(pane_id.to_string(), PendingRemotePane::Diff(record));
            return;
        }
        _ => {}
    }
    if let Some(context) = remote {
        if let Some(identity) = record.server_session.as_ref() {
            context.scope(pane_id).seed(identity);
        }
        let start = record
            .cwd
            .clone()
            .filter(|cwd| cwd.starts_with('/'))
            .or_else(|| space.remote_root.clone());
        let title = record.title.clone();
        let pane = DeckApp::install_remote_terminal_with_line_timestamps(
            space,
            pane_id.to_string(),
            context,
            start,
            show_line_timestamps,
            window,
            cx,
        );
        if !title.is_empty() {
            pane.update(cx, |pane, cx| pane.rename(title, cx));
        }
        return;
    }

    if let Some(identity) = record.server_session.as_ref() {
        space.scope(pane_id).seed(identity);
    }
    let cwd = record
        .cwd
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| space.root.clone());
    let title = record.title;
    let pane = DeckApp::install_local_terminal_with_line_timestamps(
        space,
        pane_id.to_string(),
        cwd,
        show_line_timestamps,
        window,
        cx,
    );
    if !title.is_empty() {
        pane.update(cx, |pane, cx| pane.rename(title, cx));
    }
}
