//! One-time import under the local server lock. Never run for SSH or --stdio.
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use cob_server_protocol::{
    DEFAULT_SESSION, PaneRecord, SessionSnapshot, WorkspaceLayout, WorkspaceSnapshot,
};
use cob_workspace::Workspace;
use cobdeck_server::state::StateLayout;
use serde::Deserialize;

#[derive(Default, Deserialize)]
struct Registry {
    #[serde(default)]
    version: u32,
    workspaces: Vec<Workspace>,
}

#[derive(Default, Deserialize)]
struct Layouts {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    workspaces: BTreeMap<String, WorkspaceLayout>,
}

fn legacy<T: Default + serde::de::DeserializeOwned>(
    desktop: &Path,
    backup: &Path,
    name: &str,
) -> Result<T> {
    let path = desktop.join(name);
    if !path.try_exists()? {
        return Ok(T::default());
    }
    let data = fs::read(&path)?;
    let parsed =
        serde_json::from_slice(&data).with_context(|| format!("invalid {}", path.display()))?;
    let saved = backup.join(name);
    if !saved.try_exists()? {
        cob_persist::write_atomic(&saved, &data)?;
    }
    Ok(parsed)
}

pub(super) fn import_once(desktop: &Path, layout: &StateLayout) -> Result<()> {
    let backup = layout.state_dir().join("migration-v1");
    let marker = backup.join("complete");
    let target = layout.sessions_dir().join("default.json");
    if marker.try_exists()? {
        ensure!(
            target.try_exists()?,
            "missing migrated session {}",
            target.display()
        );
        return Ok(());
    }
    fs::create_dir_all(&backup)?;
    // The snapshot is the commit point. A crash before writing the marker
    // must never replay legacy layouts over a committed revision.
    if !target.try_exists()? {
        let registry: Registry = legacy(desktop, &backup, "workspaces.json")?;
        let mut layouts: Layouts = legacy(desktop, &backup, "layouts.json")?;
        ensure!(
            registry.version <= cob_workspace::STATE_VERSION,
            "newer workspaces.json"
        );
        ensure!(layouts.version <= 1, "newer layouts.json");
        let mut session = SessionSnapshot {
            session_id: DEFAULT_SESSION.into(),
            revision: 0,
            idle_days: 7,
            workspaces: Vec::new(),
        };
        let mut roots = HashSet::new();
        let mut ids = HashSet::new();
        for ws in registry.workspaces {
            let Some(root) = ws.local_root() else {
                continue;
            };
            ensure!(
                root.is_absolute() && !ws.id.is_empty() && ids.insert(ws.id.clone()),
                "invalid local workspace {}",
                ws.id
            );
            // Keep offline drives in the tree. A later open can revive them.
            let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
            ensure!(
                roots.insert(root.clone()),
                "duplicate workspace {}",
                root.display()
            );
            let mut layout = layouts
                .workspaces
                .remove(&ws.id)
                .filter(|l| !l.layout.tabs.is_empty());
            if let Some(layout) = &mut layout {
                let leaves: HashSet<_> =
                    layout.layout.tabs.iter().flat_map(|t| t.leaves()).collect();
                layout.panes.retain(|id, _| leaves.contains(id.as_str()));
                for leaf in leaves {
                    // Older terminal-only layouts may omit pane records.
                    let pane = layout
                        .panes
                        .entry(leaf.to_owned())
                        .or_insert_with(|| PaneRecord::terminal("", ws.root_display()));
                    pane.server_session = None;
                }
            }
            session.workspaces.push(WorkspaceSnapshot {
                id: format!("ws-{}", session.workspaces.len() + 1),
                root: root.to_string_lossy().into_owned(),
                attached: !ws.is_closed(),
                last_active_at: ws.last_opened_at(),
                name: ws.name,
                revision: 0,
                layout,
            });
        }
        cob_persist::write_atomic(&target, &serde_json::to_vec(&session)?)?;
    }
    cob_persist::write_atomic(&marker, b"1\n")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cob_workspace::WorkspaceSet;

    #[test]
    fn local_import_is_atomic_repeatable_and_keeps_rollback_files() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path();
        let layout = StateLayout::new(old.join("local-server"));
        layout.ensure().unwrap();
        let mut registry = WorkspaceSet::new_default(old.to_owned()).unwrap();
        let ws = registry.active_id().unwrap().to_owned();
        registry.set_closed(&ws, true);
        registry.rename(&ws, "Original");
        registry.save(&old.join("workspaces.json")).unwrap();
        let original = fs::read(old.join("workspaces.json")).unwrap();
        fs::write(old.join("layouts.json"), "{").unwrap();
        assert!(import_once(old, &layout).is_err());
        let target = layout.sessions_dir().join("default.json");
        assert!(!target.exists());
        let mut saved = WorkspaceLayout {
            layout: Default::default(),
            panes: Default::default(),
        };
        saved
            .layout
            .add_tab(cob_layout::TabLayout::new("tab", "my tab", "pane"));
        saved.panes.insert(
            "pane".into(),
            PaneRecord::terminal("shell", "here")
                .with_line_timestamps(true)
                .with_server_session("12", "old"),
        );
        let bytes = serde_json::to_vec(&serde_json::json!({"version":1,"workspaces":{(ws):saved}}))
            .unwrap();
        fs::write(old.join("layouts.json"), &bytes).unwrap();
        import_once(old, &layout).unwrap();
        let mut session: SessionSnapshot =
            serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
        assert_eq!(session.workspaces.len(), 1);
        let row = &session.workspaces[0];
        assert!(!row.attached);
        assert_eq!(row.name, "Original");
        let record = &row.layout.as_ref().unwrap().panes["pane"];
        assert!(record.show_line_timestamps && record.server_session.is_none());
        for (file, data) in [("workspaces.json", original), ("layouts.json", bytes)] {
            assert_eq!(fs::read(old.join(file)).unwrap(), data);
            assert_eq!(
                fs::read(layout.state_dir().join("migration-v1").join(file)).unwrap(),
                data
            );
        }
        session.revision = 42;
        let committed = serde_json::to_vec(&session).unwrap();
        fs::write(&target, &committed).unwrap();
        fs::remove_file(layout.state_dir().join("migration-v1/complete")).unwrap();
        import_once(old, &layout).unwrap();
        import_once(old, &layout).unwrap();
        assert_eq!(fs::read(&target).unwrap(), committed);
    }
}
