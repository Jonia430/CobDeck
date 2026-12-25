//! One ordered command stream per active host. A remote layout is never
//! restored from the desktop cache before the server snapshot arrives.
use super::*;
use cob_server_protocol::{SessionSnapshot, TOPIC_TREE_CHANGED, TreeUpdate, WorkspaceSnapshot};

enum Command {
    Save(TreeUpdate),
    Open(String),
    Detach(String),
    Rename(String, String),
    Retention(u32),
}

pub(super) struct Tree {
    client: Arc<Client>,
    tx: async_channel::Sender<Command>,
    pending: Option<String>,
    rows: HashMap<String, WorkspaceSnapshot>,
    days: u32,
}

impl Tree {
    pub(super) fn retention(&mut self, days: u32) {
        if self.days != days {
            self.days = days;
            let _ = self.tx.try_send(Command::Retention(days));
        }
    }
    pub(super) fn save(&mut self, id: &str, layout: &WorkspaceLayout) {
        let Some(row) = self.rows.get_mut(id) else {
            return;
        };
        if !row.attached || row.layout.as_ref() == Some(layout) {
            return;
        }
        let update = TreeUpdate {
            workspace_id: row.id.clone(),
            expected_revision: row.revision,
            layout: layout.clone(),
        };
        if self.tx.try_send(Command::Save(update)).is_ok() {
            row.layout = Some(layout.clone());
            row.revision += 1;
        }
    }
    pub(super) fn rename(&mut self, id: &str, name: String) {
        if let Some(row) = self.rows.get(id) {
            let _ = self.tx.try_send(Command::Rename(row.id.clone(), name));
        }
    }
    pub(super) fn detach(&mut self, id: &str) {
        if let Some(row) = self.rows.get_mut(id) {
            row.attached = false;
            row.layout = None;
            let _ = self.tx.try_send(Command::Detach(row.id.clone()));
        }
    }
}

async fn drive(
    client: Arc<Client>,
    rx: async_channel::Receiver<Command>,
    out: async_channel::Sender<Result<(SessionSnapshot, bool), String>>,
) -> Result<(), String> {
    let mut events = client.event_receiver().await;
    let first = client.attach_tree().await.map_err(|e| e.to_string())?;
    let mut revision = first.revision;
    if out.send(Ok((first, true))).await.is_err() {
        return Ok(());
    }
    loop {
        tokio::select! {
            request = rx.recv() => {
                let Ok(request) = request else {break};
                let result = match request {
                    Command::Save(update)=>client.update_tree(&update).await.map(|_|()).map_err(|e|e.to_string()),
                    Command::Rename(id,name)=>client.rename_tree_workspace(id,name).await.map(|_|()).map_err(|e|e.to_string()),
                    Command::Detach(id)=>client.detach_workspace(id).await.map(|_|()).map_err(|e|e.to_string()),
                    Command::Retention(days)=>client.set_tree_retention(days).await.map(|_|()).map_err(|e|e.to_string()),
                    Command::Open(root)=>ServerFs::open(client.clone(),&root).await.map(|_|()).map_err(|e|e.to_string()),
                };
                if let Err(e)=result {
                    let _=out.send(Err(e)).await;
                    let fresh=client.attach_tree().await.map_err(|e|e.to_string())?;
                    revision=fresh.revision;
                    if out.send(Ok((fresh,true))).await.is_err(){break}
                }
            }
            event = events.recv() => {
                let Some(event) = event else {break};
                if event.topic != TOPIC_TREE_CHANGED || event.seq <= revision {continue}
                let snapshot = serde_json::from_value(event.payload).map_err(|e|e.to_string())?;
                revision=event.seq;
                if out.send(Ok((snapshot,false))).await.is_err(){break}
            }
        }
    }
    Ok(())
}

impl DeckApp {
    pub(super) fn await_tree(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(client) = self.remote.as_ref().and_then(|r| r.client.clone()) else {
            return false;
        };
        if let Some(tree) = self
            .tree
            .as_mut()
            .filter(|t| Arc::ptr_eq(&client, &t.client))
        {
            if tree.rows.get(id).is_some_and(|w| w.attached) {
                return false;
            }
            tree.pending = Some(id.to_owned());
            if let Some(root) = self.workspaces.get(id).and_then(Workspace::remote_root) {
                let _ = tree.tx.try_send(Command::Open(root.to_owned()));
            }
            return true;
        }
        let (tx, rx) = async_channel::unbounded();
        let (out, inbox) = async_channel::unbounded();
        self.tree = Some(Tree {
            client: client.clone(),
            tx,
            pending: Some(id.to_owned()),
            rows: HashMap::new(),
            days: 0,
        });
        let worker = client.clone();
        crate::runtime::runtime().spawn(async move {
            if let Err(e) = drive(worker, rx, out.clone()).await {
                let _ = out.send(Err(e)).await;
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let mut initial = true;
            while let Ok(message) = inbox.recv().await {
                if this
                    .update_in(cx, |app, window, cx| {
                        if !app
                            .remote
                            .as_ref()
                            .and_then(|r| r.client.as_ref())
                            .is_some_and(|c| Arc::ptr_eq(c, &client))
                        {
                            return false;
                        }
                        match message {
                            Ok((snapshot, force)) => {
                                app.project_tree(snapshot, initial, force, window, cx);
                                initial = false;
                            }
                            Err(error) => {
                                if initial {
                                    app.tree = None;
                                } else if let Some(tree) = app.tree.as_mut() {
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
        let Some(tree) = self.tree.as_mut() else {
            return;
        };
        let previous = self.active_ws.clone();
        let mut invalidate = Vec::new();
        let mut refresh = false;
        let mut first = None;
        let empty = snapshot.workspaces.is_empty();
        if initial {
            tree.days = snapshot.idle_days;
            let local = cx.global::<Prefs>().workspace_session_idle_days.max(1);
            if local != prefs::DEFAULT_WORKSPACE_SESSION_IDLE_DAYS {
                tree.retention(local);
            }
            tree.days = local;
        }
        for row in snapshot.workspaces {
            let id = match self.workspaces.find_remote(&row.root) {
                Some(ws) => ws.id.clone(),
                None => match self.workspaces.add_remote(row.root.clone()) {
                    Ok(ws) => ws.id,
                    Err(_) => continue,
                },
            };
            self.workspaces.rename(&id, row.name.clone());
            if row.attached && first.is_none() && !self.hidden_workspaces.contains(&id) {
                first = Some(id.clone());
            }
            if let Some(old) = tree.rows.get(&id) {
                if !force && old.revision > row.revision {
                    continue;
                }
                if old.attached == row.attached && old.layout == row.layout {
                    tree.rows.insert(id, row);
                    continue;
                }
            }
            if self
                .spaces
                .get(&id)
                .is_some_and(|s| s.panes.values().any(|p| p.is_dirty(cx)))
            {
                log::warn!("deferring remote layout for workspace with unsaved editors");
                continue;
            }
            self.workspaces.set_closed(&id, !row.attached);
            invalidate.push(id.clone());
            self.spaces.remove(&id);
            self.server_sessions.remove_workspace(&id);
            self.layouts.workspaces.remove(&id);
            if let Some(layout) = &row.layout {
                self.layouts.workspaces.insert(id.clone(), layout.clone());
            }
            refresh |= previous == id;
            tree.rows.insert(id, row);
        }
        let mut target = tree.pending.take();
        if !initial
            && target
                .as_ref()
                .is_some_and(|id| !tree.rows.get(id).is_some_and(|row| row.attached))
        {
            tree.pending = target.take();
        }
        if initial
            && !empty
            && !target
                .as_ref()
                .is_some_and(|id| tree.rows.get(id).is_some_and(|w| w.attached))
        {
            target = first.clone();
        }
        if target.is_none() && refresh {
            target = if tree.rows.get(&previous).is_some_and(|w| w.attached) {
                Some(previous.clone())
            } else {
                first
            };
        }
        if let Some(host) = self.active_host_id() {
            for id in invalidate {
                self.drop_workspace_pane_docks(&host, &id);
            }
        }
        if let Some(id) = target {
            self.activate_workspace(&id, window, cx);
        } else if (initial || refresh) && !self.spaces.contains_key(&previous) {
            self.active_ws.clear();
            self.stop_files_watcher();
        } else {
            self.workspaces.activate(&previous);
        }
        self.save_workspaces();
        cx.notify();
    }
}
