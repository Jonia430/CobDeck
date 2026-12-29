//! Default user session. Serialize durable changes before publishing a revision.
use crate::{CoreError, SessionHost};
use cob_server_protocol::*;
use std::{
    collections::HashSet,
    io,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub struct SessionState {
    pub(crate) session: SessionSnapshot,
    path: Option<PathBuf>,
    pub(crate) clients: usize,
    pub(crate) stopping: bool,
    pub(crate) upgrade_pending: bool,
    pub(crate) idle_since: u64,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            session: SessionSnapshot {
                session_id: DEFAULT_SESSION.into(),
                revision: 0,
                idle_days: 7,
                workspaces: vec![],
            },
            path: None,
            clients: 0,
            stopping: false,
            upgrade_pending: false,
            idle_since: now(),
        }
    }
}

pub(crate) fn clear_terminals(ws: &mut WorkspaceSnapshot) {
    if let Some(layout) = &mut ws.layout {
        for pane in layout.panes.values_mut() {
            pane.server_session = None;
        }
    }
}

impl SessionState {
    pub(crate) fn load(path: PathBuf) -> io::Result<Self> {
        let mut manager = Self::default();
        match std::fs::read(&path) {
            Ok(data) => {
                manager.session = serde_json::from_slice(&data).map_err(io::Error::other)?;
                for ws in &mut manager.session.workspaces {
                    clear_terminals(ws);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        manager.path = Some(path);
        Ok(manager)
    }

    pub(crate) fn snapshot(&self) -> SessionSnapshot {
        let mut view = self.session.clone();
        for ws in &mut view.workspaces {
            if !ws.attached {
                ws.layout = None;
            }
        }
        view
    }

    pub(crate) fn commit(&mut self, mut next: SessionSnapshot) -> Result<(), CoreError> {
        if self.session == next {
            return Ok(());
        }
        next.revision += 1;
        if let Some(path) = &self.path {
            let mut disk = next.clone();
            // Numeric PTY ids are only unique within this daemon incarnation.
            for ws in &mut disk.workspaces {
                clear_terminals(ws);
            }
            let data = serde_json::to_vec(&disk)
                .map_err(|e| CoreError::new(ErrorCode::Internal, e.to_string()))?;
            cob_persist::write_atomic(path, &data)
                .map_err(|e| CoreError::new(ErrorCode::Internal, e.to_string()))?;
        }
        self.session = next;
        Ok(())
    }

    pub(crate) fn open(&mut self, info: &WorkspaceInfo) -> Result<(), CoreError> {
        let mut next = self.session.clone();
        if let Some(ws) = next.workspaces.iter_mut().find(|ws| ws.id == info.id) {
            if ws.attached {
                return Ok(());
            }
            ws.attached = true;
            ws.last_active_at = now();
            ws.revision += 1;
        } else {
            next.workspaces.push(WorkspaceSnapshot {
                id: info.id.clone(),
                root: info.root.clone(),
                name: info.name.clone(),
                attached: true,
                last_active_at: now(),
                revision: 0,
                layout: None,
            });
        }
        self.commit(next)
    }

    pub(crate) fn detach(&mut self, id: &str) -> Result<(), CoreError> {
        let mut next = self.session.clone();
        let ws = next
            .workspaces
            .iter_mut()
            .find(|ws| ws.id == id)
            .ok_or_else(|| CoreError::workspace_not_found(id))?;
        if ws.attached {
            ws.attached = false;
            ws.last_active_at = now();
            ws.revision += 1;
        }
        self.commit(next)
    }

    pub(crate) fn update(
        &mut self,
        change: TreeUpdate,
        host: &SessionHost,
    ) -> Result<u64, CoreError> {
        let mut next = self.session.clone();
        let mut ids: HashSet<_> = next
            .workspaces
            .iter()
            .filter(|ws| ws.id != change.workspace_id)
            .flat_map(terminal_ids)
            .collect();
        let ws = next
            .workspaces
            .iter_mut()
            .find(|ws| ws.id == change.workspace_id)
            .ok_or_else(|| CoreError::workspace_not_found(&change.workspace_id))?;
        if !ws.attached || change.expected_revision != ws.revision {
            return Err(CoreError::new(
                ErrorCode::Conflict,
                "workspace detached or layout revision changed",
            ));
        }
        let layout = change.layout;
        let leaves: Vec<_> = layout
            .layout
            .tabs
            .iter()
            .flat_map(|tab| tab.leaves())
            .collect();
        if leaves.len() != layout.panes.len()
            || leaves.iter().any(|id| !layout.panes.contains_key(*id))
        {
            return Err(CoreError::invalid_params(
                "pane records must match layout leaves",
            ));
        }
        for pane in layout.panes.values() {
            if (pane.kind == PaneKind::Chat) != pane.chat.is_some() {
                return Err(CoreError::invalid_params("missing or unexpected chat reference"));
            }
            if matches!(pane.kind, PaneKind::Editor | PaneKind::Diff) && pane.path.is_none() && pane.commit.is_none() {
                return Err(CoreError::invalid_params("missing file or revision"));
            }
            if let Some(identity) = &pane.server_session {
                let id = identity
                    .session_id
                    .parse::<u64>()
                    .map_err(|_| CoreError::invalid_params("invalid terminal id"))?;
                if pane.kind != PaneKind::Terminal || !ids.insert(id) || host.get(id).is_none() {
                    return Err(CoreError::invalid_params("unknown or duplicate terminal"));
                }
            }
        }
        let removed: Vec<_> = terminal_ids(ws).filter(|id| !ids.contains(id)).collect();
        ws.layout = Some(layout);
        ws.last_active_at = now();
        ws.revision += 1;
        let rev = ws.revision;
        self.commit(next)?;
        for id in removed {
            let _ = host.close(id);
        }
        Ok(rev)
    }
}

pub(crate) fn terminal_ids(ws: &WorkspaceSnapshot) -> impl Iterator<Item = u64> + '_ {
    ws.layout
        .iter()
        .flat_map(|l| l.panes.values())
        .filter_map(|p| p.server_session.as_ref()?.session_id.parse().ok())
}
