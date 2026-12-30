//! One ordered command stream per active host. A workspace layout is never
//! restored from the desktop cache before the server snapshot arrives.
use super::{DeckApp, PaneItem, RemoteBackendError, Space, pending_remote_terminals};
use crate::i18n::tr_args;
use crate::layout_store::WorkspaceLayout;
use crate::prefs::{self, Prefs};
use crate::server_backend::ServerFs;
use cob_server_client::Client;
use cob_server_protocol::{SessionSnapshot, TOPIC_TREE_CHANGED, TreeUpdate, WorkspaceSnapshot};
use cob_workspace::{Workspace, WorkspaceSet};
use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

// Optimistically queued saves depend on the previous save succeeding.
// Otherwise the next expected revision could match another client's edit.
#[derive(Clone, Default)]
struct SaveChain(Arc<AtomicBool>);

impl SaveChain {
    fn invalidate(&self) {
        self.0.store(true, Ordering::Release);
    }
    fn is_invalid(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

enum Command {
    Save(TreeUpdate, SaveChain),
    Refresh,
    // An open resolves a root. Its UI ID only correlates the failure reply.
    Open { ui_id: String, root: String },
    Detach { server_id: String },
    Delete { server_id: String },
    Rename { server_id: String, name: String },
    Retention(u32),
    Finish(async_channel::Sender<()>),
}

enum TreeEvent {
    Snapshot(SessionSnapshot, bool),
    Failed(String),
    Disconnected,
    OpenFailed { ui_id: String, error: String },
}

pub(super) struct Tree {
    client: Arc<Client>,
    tx: async_channel::Sender<Command>,
    initializing: bool,
    finishing: bool,
    pending: Option<String>,
    /// An explicit click/open wins over the default first attached workspace.
    explicit: bool,
    /// Snapshots are complete. While hidden, retain just the newest one.
    background: Option<(SessionSnapshot, bool)>,
    /// UI workspace IDs are local to this host. Only the snapshot's own
    /// workspace ID can be sent back to Server for a mutation.
    rows_by_ui_id: HashMap<String, WorkspaceSnapshot>,
    days: u32,
    chains: HashMap<String, SaveChain>,
    deferred: HashSet<String>,
}

impl Tree {
    /// Queue a barrier behind this window's last local layout update. Only
    /// the application owns this process, so exit must wait for the reply.
    pub(super) fn finish_local(&mut self) -> Option<async_channel::Receiver<()>> {
        if !self.client.is_local() || self.finishing {
            return None;
        }
        self.finishing = true;
        let (tx, rx) = async_channel::bounded(1);
        self.tx.try_send(Command::Finish(tx)).ok()?;
        Some(rx)
    }

    pub(super) fn deferred(&self, ui_id: &str) -> bool {
        self.deferred.contains(ui_id)
    }

    pub(super) fn awaiting(&self, ui_id: &str) -> bool {
        self.initializing || self.pending.as_deref() == Some(ui_id)
    }

    pub(super) fn retention(&mut self, days: u32) {
        if self.days != days {
            self.days = days;
            let _ = self.tx.try_send(Command::Retention(days));
        }
    }
    pub(super) fn save(&mut self, ui_id: &str, layout: &WorkspaceLayout) {
        let Some(row) = self.rows_by_ui_id.get_mut(ui_id) else {
            return;
        };
        if self.deferred.contains(ui_id) || !row.attached || row.layout.as_ref() == Some(layout) {
            return;
        }
        let update = TreeUpdate {
            workspace_id: row.id.clone(),
            expected_revision: row.revision,
            layout: layout.clone(),
        };
        let chain = self.chains.entry(ui_id.to_owned()).or_default();
        if !chain.is_invalid()
            && self
                .tx
                .try_send(Command::Save(update, chain.clone()))
                .is_ok()
        {
            row.layout = Some(layout.clone());
            row.revision += 1;
        }
    }
    pub(super) fn rename(&mut self, ui_id: &str, name: String) {
        if let Some(row) = self.rows_by_ui_id.get(ui_id) {
            let _ = self.tx.try_send(Command::Rename {
                server_id: row.id.clone(),
                name,
            });
        }
    }
    pub(super) fn delete(&mut self, ui_id: &str) {
        if let Some(row) = self.rows_by_ui_id.remove(ui_id) {
            self.deferred.remove(ui_id);
            self.chains.remove(ui_id);
            let _ = self.tx.try_send(Command::Delete { server_id: row.id });
        }
    }

    pub(super) fn detach(&mut self, ui_id: &str) {
        if let Some(row) = self.rows_by_ui_id.get_mut(ui_id) {
            row.attached = false;
            row.layout = None;
            let _ = self.tx.try_send(Command::Detach {
                server_id: row.id.clone(),
            });
        }
    }
}

async fn drive(
    client: Arc<Client>,
    rx: async_channel::Receiver<Command>,
    out: async_channel::Sender<TreeEvent>,
) -> Result<(), String> {
    let mut events = client
        .events_matching(|event| event.topic == TOPIC_TREE_CHANGED)
        .await;
    let first = client.attach_tree().await.map_err(|e| e.to_string())?;
    let mut revision = first.revision;
    if out.send(TreeEvent::Snapshot(first, true)).await.is_err() {
        return Ok(());
    }
    loop {
        tokio::select! {
            request = rx.recv() => {
                let Ok(request) = request else {break};
                let result = match request {
                    Command::Finish(ack) => {
                        let _ = ack.try_send(());
                        break;
                    }
                    Command::Refresh => {
                        let fresh = client.attach_tree().await.map_err(|e| e.to_string())?;
                        revision = fresh.revision;
                        if out.send(TreeEvent::Snapshot(fresh, false)).await.is_err() {break}
                        continue;
                    }
                    Command::Save(update, chain) => {
                        if chain.is_invalid() {continue}
                        client.update_tree(&update).await.map(|_|()).map_err(|e| {
                            chain.invalidate();
                            e.to_string()
                        })
                    }
                    Command::Rename { server_id, name } => client.rename_tree_workspace(server_id, name).await.map(|_|()).map_err(|e|e.to_string()),
                    Command::Delete { server_id } => client.delete_workspace(server_id).await.map(|_|()).map_err(|e|e.to_string()),
                    Command::Detach { server_id } => client.detach_workspace(server_id).await.map(|_|()).map_err(|e|e.to_string()),
                    Command::Retention(days)=>client.set_tree_retention(days).await.map(|_|()).map_err(|e|e.to_string()),
                    Command::Open { ui_id, root } => {
                        match ServerFs::open(client.clone(), &root).await {
                            Ok(_) => {
                                // Idempotent open need not generate a change event.
                                let fresh = client.attach_tree().await.map_err(|e| e.to_string())?;
                                revision = fresh.revision;
                                if out.send(TreeEvent::Snapshot(fresh, false)).await.is_err() {break}
                            }
                            Err(error) => {
                                let _ = out.send(TreeEvent::OpenFailed { ui_id, error: error.to_string() }).await;
                            }
                        }
                        continue;
                    }
                };
                if let Err(e)=result {
                    let _=out.send(TreeEvent::Failed(e)).await;
                    let fresh=client.attach_tree().await.map_err(|e|e.to_string())?;
                    revision=fresh.revision;
                    if out.send(TreeEvent::Snapshot(fresh, true)).await.is_err(){break}
                }
            }
            event = events.recv() => {
                let Some(event) = event else {break};
                if event.topic != TOPIC_TREE_CHANGED || event.seq <= revision {continue}
                let snapshot = serde_json::from_value(event.payload).map_err(|e|e.to_string())?;
                revision=event.seq;
                if out.send(TreeEvent::Snapshot(snapshot, false)).await.is_err(){break}
            }
        }
    }
    Ok(())
}

// A host can be parked between requesting A and receiving its failure.
// A newer choice B must still activate when the next snapshot arrives.
fn clear_failed_open(pending: &mut Option<String>, ui_id: &str) {
    pending.take_if(|current| current == ui_id);
}
/// Resolve a server snapshot within one host without projecting detached
/// rows that have never been opened in this UI.
fn project_workspace_id(
    workspaces: &mut WorkspaceSet,
    row: &WorkspaceSnapshot,
    local: bool,
) -> Option<String> {
    let existing = if local {
        workspaces.find_projected_local(Path::new(&row.root))
    } else {
        workspaces.find_remote(&row.root)
    };
    match existing {
        Some(workspace) => Some(workspace.id.clone()),
        None if !row.attached => None,
        None if local => Some(workspaces.project_local(row.root.clone().into()).id),
        None => workspaces
            .add_remote(row.root.clone())
            .ok()
            .map(|workspace| workspace.id),
    }
}
fn has_unrestorable_panes(space: &Space, cx: &App) -> bool {
    space
        .panes
        .values()
        .any(|pane| pane.is_dirty(cx) || pane.terminal().is_some_and(|p| p.read(cx).is_plain_ssh()))
}

impl DeckApp {
    pub(super) fn server_client(&self) -> Option<Arc<Client>> {
        let client = if self.is_remote() {
            self.host.remote.as_ref()?.client.clone()
        } else {
            self.local_client.clone()
        };
        client.filter(|c| !c.is_closed())
    }

    pub(super) fn connect_local_server(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.local_host.clone().filter(|_| !self.is_remote()) else {
            return;
        };
        self.host.active_ws = id.to_owned();
        if self.local_connecting {
            return;
        }
        self.local_connecting = true;
        let reconnect = self.local_client.take().is_some();
        self.host.tree = None;
        self.stop_file_updates();
        if reconnect {
            self.host_generation = self.host_generation.wrapping_add(1);
            for space in self.host.spaces.values_mut() {
                space.backend_connecting = false;
                space.backend = None;
            }
        }
        let (tx, rx) = async_channel::bounded(1);
        crate::runtime::runtime().spawn(async move {
            let mut result = host.connect().await;
            // A failed pipe may precede the child exit or release of its lock.
            if reconnect {
                for ms in [100, 300, 900, 2000] {
                    if result.is_ok() || tx.is_closed() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    result = host.connect().await;
                }
            }
            let _ = tx.send(result).await;
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(result) = rx.recv().await else { return };
            let _ = this.update_in(cx, |app, window, cx| {
                app.local_connecting = false;
                if app.is_remote() {
                    return;
                }
                match result {
                    Ok(client) => {
                        app.local_client = Some(client);
                        let active = app.host.active_ws.clone();
                        app.await_tree(&active, window, cx);
                    }
                    Err(error) => {
                        log::error!("local server: {error:#}");
                        window.push_notification(
                            Notification::error(tr_args(
                                "本地服务连接失败，请点击工作区重试：{error}",
                                &[("error", format!("{error:#}"))],
                            )),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn request_tree_workspace(&mut self, id: &str) {
        if let Some(tree) = &mut self.host.tree
            && tree.initializing
            && tree.pending.as_deref() == Some(id)
        {
            tree.explicit = true;
        }
    }

    pub(super) fn resume_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = &mut self.host.tree else {
            return;
        };
        if let Some((snapshot, force)) = tree.background.take() {
            let initial = tree.initializing;
            self.project_tree(snapshot, initial, force, window, cx);
        }
    }

    pub(super) fn await_tree(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // A Server becoming available must not replay its layout over shells
        // the user opened after a deployment failure. Adopt its tree once the
        // temporary SSH panes have been closed.
        if self
            .host
            .tree
            .as_ref()
            .is_none_or(|tree| tree.client.is_closed())
            && self.host.spaces.values().any(|space| {
                space
                    .panes
                    .values()
                    .filter_map(PaneItem::terminal)
                    .any(|pane| pane.read(cx).is_plain_ssh())
            })
        {
            return false;
        }
        let Some(client) = self.server_client() else {
            if !self.is_remote() && self.local_host.is_some() {
                self.connect_local_server(id, window, cx);
                return true;
            }
            return false;
        };
        if let Some(tree) = self
            .host
            .tree
            .as_mut()
            .filter(|t| Arc::ptr_eq(&client, &t.client))
        {
            if tree.rows_by_ui_id.get(id).is_some_and(|w| w.attached) || tree.deferred.contains(id)
            {
                return false;
            }
            if tree.awaiting(id) {
                tree.pending = Some(id.to_owned());
                return true;
            }
            if let Some(root) = self.host.workspaces.get(id).map(Workspace::root_display) {
                tree.pending = Some(id.to_owned());
                let _ = tree.tx.try_send(Command::Open {
                    ui_id: id.to_owned(),
                    root: root.to_owned(),
                });
            }
            return true;
        }
        let (tx, rx) = async_channel::unbounded();
        let (out, inbox) = async_channel::unbounded();
        self.host.tree = Some(Tree {
            client: client.clone(),
            tx,
            initializing: true,
            finishing: false,
            pending: Some(id.to_owned()),
            explicit: false,
            background: None,
            rows_by_ui_id: HashMap::new(),
            days: 0,
            chains: HashMap::new(),
            deferred: HashSet::new(),
        });
        let worker = client.clone();
        crate::runtime::runtime().spawn(async move {
            let result = drive(worker.clone(), rx, out.clone()).await;
            if worker.is_local() && worker.is_closed() {
                let _ = out.send(TreeEvent::Disconnected).await;
            } else if let Err(e) = result {
                let _ = out.send(TreeEvent::Failed(e)).await;
            }
        });
        let host = self.active_host_id();
        cx.spawn_in(window, async move |this, cx| {
            let mut initial = true;
            while let Ok(message) = inbox.recv().await {
                if this
                    .update_in(cx, |app, window, cx| {
                        if app.active_host_id() != host {
                            let Some(slot) = host.as_ref().and_then(|id| app.hosts.get_mut(id))
                            else {
                                return false;
                            };
                            let Some(tree) = slot
                                .state
                                .tree
                                .as_mut()
                                .filter(|t| Arc::ptr_eq(&t.client, &client))
                            else {
                                return false;
                            };
                            match message {
                                TreeEvent::Snapshot(snapshot, force) => {
                                    let force =
                                        force || tree.background.as_ref().is_some_and(|(_, f)| *f);
                                    tree.background = Some((snapshot, force));
                                    initial = false;
                                }
                                TreeEvent::Disconnected => {
                                    slot.state.tree = None;
                                    return false;
                                }
                                TreeEvent::OpenFailed { ui_id, error } => {
                                    clear_failed_open(&mut tree.pending, &ui_id);
                                    log::warn!("background workspace: {error}");
                                }
                                TreeEvent::Failed(error) => {
                                    tree.pending = None;
                                    log::warn!("background workspace: {error}");
                                    if initial {
                                        slot.state.tree = None;
                                        return false;
                                    }
                                }
                            }
                            return true;
                        }
                        if !app
                            .host
                            .tree
                            .as_ref()
                            .is_some_and(|t| Arc::ptr_eq(&t.client, &client))
                        {
                            return false;
                        }
                        if app.host.tree.as_ref().is_some_and(|tree| tree.finishing) {
                            return true;
                        }
                        match message {
                            TreeEvent::Disconnected => {
                                let id = app.host.active_ws.clone();
                                app.connect_local_server(&id, window, cx);
                                return false;
                            }
                            TreeEvent::Snapshot(snapshot, force) => {
                                app.project_tree(snapshot, initial, force, window, cx);
                                initial = false;
                            }
                            TreeEvent::OpenFailed { ui_id: id, error } => {
                                if let Some(tree) = app.host.tree.as_mut() {
                                    clear_failed_open(&mut tree.pending, &id);
                                }
                                app.remote_backend_failed(
                                    &id,
                                    RemoteBackendError::Workspace(error.clone().into()),
                                    cx,
                                );
                                window.push_notification(Notification::error(error), cx);
                            }
                            TreeEvent::Failed(error) => {
                                if initial {
                                    app.host.tree = None;
                                    // A server without tree support can still serve
                                    // files and terminals for the active workspace.
                                    let id = app.host.active_ws.clone();
                                    if let Some(root) =
                                        app.host.spaces.get(&id).and_then(|s| s.remote_root.clone())
                                    {
                                        app.connect_server_backend(id, root, window, cx);
                                    }
                                } else if let Some(tree) = app.host.tree.as_mut() {
                                    tree.pending = None;
                                }
                                window.push_notification(Notification::error(error), cx);
                            }
                        }
                        true
                    })
                    .ok()
                    != Some(true)
                {
                    break;
                }
            }
        })
        .detach();
        true
    }

    fn project_tree(
        &mut self,
        snapshot: SessionSnapshot,
        initial: bool,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tree) = self.host.tree.as_mut() else {
            return;
        };
        let previous = self.host.active_ws.clone();
        let mut invalidate = Vec::new();
        let mut refresh = false;
        let mut first = None;
        let empty = snapshot.workspaces.is_empty();
        if initial {
            tree.initializing = false;
            tree.days = snapshot.idle_days;
            let local = cx.global::<Prefs>().workspace_session_idle_days.max(1);
            if tree.client.is_local() || local != prefs::DEFAULT_WORKSPACE_SESSION_IDLE_DAYS {
                tree.retention(local);
            }
            tree.days = local;
        }
        for row in snapshot.workspaces {
            let Some(id) =
                project_workspace_id(&mut self.host.workspaces, &row, tree.client.is_local())
            else {
                continue;
            };
            self.host.workspaces.rename(&id, row.name.clone());
            if row.attached && first.is_none() && !self.host.hidden_workspaces.contains(&id) {
                first = Some(id.clone());
            }
            // A recovery snapshot must roll back the rejected chain only.
            // Other workspaces may still have optimistic writes in the queue.
            let rejected = force && tree.chains.get(&id).is_some_and(SaveChain::is_invalid);
            if rejected {
                tree.chains.remove(&id);
            }
            if let Some(old) = tree.rows_by_ui_id.get(&id) {
                if !rejected && !tree.deferred.contains(&id) && old.revision > row.revision {
                    continue;
                }
                if !tree.deferred.contains(&id)
                    && old.attached == row.attached
                    && old.layout == row.layout
                {
                    tree.deferred.remove(&id);
                    tree.rows_by_ui_id.insert(id, row);
                    continue;
                }
            }
            // A pop-out transferred the live entities. Keep them when the
            // session was just adopted, including an in-flight editor read.
            if initial
                && row.attached
                && self.host.spaces.get(&id).is_some_and(|s| {
                    s.backend().is_some_and(|b| {
                        !b.client().is_closed()
                            && (tree.client.is_local() || Arc::ptr_eq(&tree.client, &b.client()))
                    })
                })
            {
                tree.rows_by_ui_id.insert(id, row);
                continue;
            }
            if self
                .host
                .spaces
                .get(&id)
                .is_some_and(|s| has_unrestorable_panes(s, cx))
            {
                let workspace_key = id.clone();
                if tree.deferred.insert(id.clone()) {
                    log::warn!(
                        "deferring server layout for workspace with unsaved editors or live SSH shells"
                    );
                    // A quiet server may never push another revision. Fetch its
                    // latest view once the editor has been saved or discarded.
                    let client = tree.client.clone();
                    cx.spawn(async move |this, cx| {
                        loop {
                            cx.background_executor().timer(Duration::from_secs(1)).await;
                            let pending = this.update(cx, |app, cx| {
                                if app.hosts.values().any(|slot| {
                                    slot.state.tree.as_ref().is_some_and(|t| {
                                        Arc::ptr_eq(&t.client, &client) && t.deferred.contains(&id)
                                    })
                                }) {
                                    return true;
                                }
                                let Some(tree) = app.host.tree.as_ref().filter(|t| {
                                    Arc::ptr_eq(&t.client, &client) && t.deferred.contains(&id)
                                }) else {
                                    return false;
                                };
                                if app
                                    .host
                                    .spaces
                                    .get(&id)
                                    .is_some_and(|s| has_unrestorable_panes(s, cx))
                                {
                                    return true;
                                }
                                tree.tx.try_send(Command::Refresh).is_ok()
                            });
                            if pending.ok() != Some(true) {
                                break;
                            }
                        }
                    })
                    .detach();
                }
                if initial {
                    // Numeric PTY ids can be reused after a server restart.
                    // Rebind retained editors immediately, but defer terminals
                    // until the authoritative layout can be replayed safely.
                    if tree.client.is_local() {
                        self.host.server_sessions.remove_workspace(&workspace_key);
                        if let Some(space) = self.host.spaces.get(&workspace_key) {
                            for terminal in pending_remote_terminals(space) {
                                terminal
                                    .update(cx, |pane, cx| pane.invalidate_local_projection(cx));
                            }
                        }
                    }
                    tree.rows_by_ui_id.insert(workspace_key, row);
                }
                continue;
            }
            tree.deferred.remove(&id);
            self.host.workspaces.set_closed(&id, !row.attached);
            invalidate.push(id.clone());
            self.host.spaces.remove(&id);
            self.host.server_sessions.remove_workspace(&id);
            self.host.layouts.workspaces.remove(&id);
            if let Some(layout) = &row.layout {
                self.host
                    .layouts
                    .workspaces
                    .insert(id.clone(), layout.clone());
            }
            refresh |= previous == id;
            tree.rows_by_ui_id.insert(id, row);
        }
        let mut target = tree.pending.take();
        if !initial
            && target
                .as_ref()
                .is_some_and(|id| !tree.rows_by_ui_id.get(id).is_some_and(|row| row.attached))
        {
            tree.pending = target.take();
        }
        if initial
            && !std::mem::take(&mut tree.explicit)
            && !empty
            && !target
                .as_ref()
                .is_some_and(|id| tree.rows_by_ui_id.get(id).is_some_and(|w| w.attached))
        {
            target = first.clone();
        }
        if target.is_none() && refresh {
            target = if tree
                .rows_by_ui_id
                .get(&previous)
                .is_some_and(|w| w.attached)
            {
                Some(previous.clone())
            } else {
                first
            };
        }
        let host = self.active_host_id().unwrap_or_else(|| "local".into());
        for id in invalidate {
            self.drop_workspace_pane_docks(&host, &id);
        }
        if let Some(id) = target {
            self.activate_workspace(&id, window, cx);
        } else if (initial || refresh) && !self.host.spaces.contains_key(&previous) {
            self.host.active_ws.clear();
            self.stop_file_updates();
        } else {
            self.host.workspaces.activate(&previous);
        }
        self.save_workspaces();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SaveChain, WorkspaceSet, WorkspaceSnapshot, clear_failed_open, project_workspace_id,
    };

    #[test]
    fn late_open_failure_preserves_a_newer_pending_workspace() {
        let mut pending = Some("second".to_string());
        clear_failed_open(&mut pending, "first");
        assert_eq!(pending.as_deref(), Some("second"));
        clear_failed_open(&mut pending, "second");
        assert_eq!(pending, None);
        clear_failed_open(&mut pending, "first");
        assert_eq!(pending, None);
    }

    #[test]
    fn equal_paths_on_distinct_hosts_resolve_within_each_ui_workspace_set() {
        let mut first = WorkspaceSet::default();
        let mut second = WorkspaceSet::default();
        let mut row = WorkspaceSnapshot {
            id: "server-a".into(),
            root: "/srv/project".into(),
            name: "project".into(),
            attached: true,
            last_active_at: 0,
            revision: 1,
            layout: None,
        };
        let id = project_workspace_id(&mut first, &row, false).unwrap();
        assert_eq!(first.find_remote(&row.root).unwrap().id, id);
        row.id = "server-b".into();
        row.attached = false;
        assert!(project_workspace_id(&mut second, &row, false).is_none());
        assert!(second.is_empty());
        row.attached = true;
        let other = project_workspace_id(&mut second, &row, false).unwrap();
        second.rename(&other, "other host");
        assert_ne!(
            first.get(&id).unwrap().name,
            second.get(&other).unwrap().name
        );
        // A new server snapshot can have a different ID for the same UI root.
        row.id = "server-a-after-restart".into();
        assert_eq!(project_workspace_id(&mut first, &row, false), Some(id));
    }

    #[test]
    fn failed_save_invalidates_only_its_queued_successors() {
        let first = SaveChain::default();
        let next = first.clone();
        let other_workspace = SaveChain::default();
        first.invalidate();
        assert!(next.is_invalid());
        assert!(!other_workspace.is_invalid());
        assert!(!SaveChain::default().is_invalid());
    }
}
