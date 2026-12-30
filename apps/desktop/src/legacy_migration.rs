//! One-way import from CobDeck 0.1's state files.
//!
//! This module is deliberately isolated: 0.2.0 is the only release that tries
//! to read the 0.1 layout shape. Once a state directory has been imported, a
//! marker keeps later launches on the native 0.2 files. The original JSON is
//! copied under `legacy-v0.1-backup/` before the colliding `layouts.json` is
//! replaced, so a failed rollout can be rolled back by hand.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cob_layout::Layout;
use cob_workspace::WorkspaceSet;
use serde::Deserialize;

use crate::layout_store::{LayoutStore, PaneKind, PaneRecord, WorkspaceLayout};

const LEGACY_STATE_FILE: &str = "state.json";
const LEGACY_LAYOUTS_FILE: &str = "layouts.json";
const CURRENT_WORKSPACES_FILE: &str = "workspaces.json";
const CURRENT_LAYOUTS_FILE: &str = "layouts.json";
const MIGRATION_MARKER: &str = ".legacy-0.1-imported";
const BACKUP_DIR: &str = "legacy-v0.1-backup";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MigrationReport {
    pub(crate) scopes: usize,
    pub(crate) workspaces: usize,
    pub(crate) layouts: usize,
}

#[derive(Deserialize)]
struct LegacyLayoutStore {
    #[serde(default)]
    spaces: BTreeMap<String, LegacySpace>,
}

#[derive(Deserialize)]
struct LegacySpace {
    layout: Layout,
    #[serde(default)]
    panes: BTreeMap<String, LegacyPane>,
}

#[derive(Deserialize)]
struct LegacyPane {
    #[serde(default)]
    title: String,
    #[serde(default)]
    cwd: Option<String>,
}

/// True when any local or SSH-host state directory still has an unimported 0.1
/// file. The caller uses this to avoid even constructing migration state on
/// later releases where this module has been removed.
pub(crate) fn legacy_state_present(state_dir: &Path) -> bool {
    scope_has_legacy_files(state_dir)
        || remote_scope_dirs(state_dir)
            .into_iter()
            .any(|scope| scope_has_legacy_files(&scope))
}

/// Import every detected 0.1 state scope. Scopes are independent so one
/// malformed remote host cannot prevent the local workspace from migrating.
pub(crate) fn migrate_if_needed(state_dir: &Path) -> Result<MigrationReport, String> {
    let mut report = MigrationReport::default();
    let mut errors = Vec::new();
    let backup = state_dir.join(BACKUP_DIR).join("local");
    if let Err(error) = migrate_scope(state_dir, &backup, false, &mut report) {
        errors.push(error);
    }

    for scope in remote_scope_dirs(state_dir) {
        let Some(name) = scope.file_name() else {
            continue;
        };
        let backup = state_dir.join(BACKUP_DIR).join("remote").join(name);
        if let Err(error) = migrate_scope(&scope, &backup, true, &mut report) {
            errors.push(error);
        }
    }
    if errors.is_empty() {
        Ok(report)
    } else {
        Err(errors.join("; "))
    }
}

fn remote_scope_dirs(state_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(state_dir.join("remote")) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            entry
                .file_type()
                .ok()
                .filter(|kind| kind.is_dir())
                .map(|_| entry.path())
        })
        .collect();
    dirs.sort();
    dirs
}

fn scope_has_legacy_files(scope: &Path) -> bool {
    !scope.join(MIGRATION_MARKER).exists()
        && (scope.join(LEGACY_STATE_FILE).is_file()
            || legacy_layout_file_exists(&scope.join(LEGACY_LAYOUTS_FILE)))
}

fn legacy_layout_file_exists(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    value.get("spaces").is_some_and(|spaces| spaces.is_object())
        && value.get("workspaces").is_none()
}

/// Returns whether this scope had a 0.1 file to import. A marker makes retries
/// and ordinary later starts no-ops.
fn migrate_scope(
    scope: &Path,
    backup: &Path,
    remote: bool,
    report: &mut MigrationReport,
) -> Result<bool, String> {
    if !scope_has_legacy_files(scope) {
        return Ok(false);
    }
    report.scopes += 1;
    backup_legacy_files(scope, backup)?;

    let legacy_workspaces = scope.join(LEGACY_STATE_FILE);
    if legacy_workspaces.is_file() {
        let current = scope.join(CURRENT_WORKSPACES_FILE);
        if current.exists() {
            log::info!("0.1 compatibility: keeping existing {}", current.display());
        } else {
            let workspaces = if remote {
                WorkspaceSet::load_remote_readonly(&legacy_workspaces)
            } else {
                WorkspaceSet::load_readonly(&legacy_workspaces)
            }
            .ok_or_else(|| {
                format!(
                    "0.1 compatibility: cannot parse workspaces from {}",
                    legacy_workspaces.display()
                )
            })?;
            workspaces.save(&current).map_err(|error| {
                format!(
                    "0.1 compatibility: cannot write {}: {error}",
                    current.display()
                )
            })?;
            report.workspaces += 1;
        }
    }

    let legacy_layouts = scope.join(LEGACY_LAYOUTS_FILE);
    if legacy_layout_file_exists(&legacy_layouts) {
        let bytes = std::fs::read(&legacy_layouts).map_err(|error| {
            format!(
                "0.1 compatibility: cannot read {}: {error}",
                legacy_layouts.display()
            )
        })?;
        let legacy: LegacyLayoutStore = serde_json::from_slice(&bytes).map_err(|error| {
            format!(
                "0.1 compatibility: cannot parse layouts from {}: {error}",
                legacy_layouts.display()
            )
        })?;
        let current = map_legacy_layouts(legacy);
        current
            .save(&scope.join(CURRENT_LAYOUTS_FILE))
            .map_err(|error| {
                format!(
                    "0.1 compatibility: cannot write layouts in {}: {error}",
                    scope.display()
                )
            })?;
        report.layouts += 1;
    }

    let marker = scope.join(MIGRATION_MARKER);
    cob_persist::write_atomic(&marker, b"CobDeck 0.1 imported\n").map_err(|error| {
        format!(
            "0.1 compatibility: could not write marker {}: {error}",
            marker.display()
        )
    })?;
    Ok(true)
}

fn map_legacy_layouts(legacy: LegacyLayoutStore) -> LayoutStore {
    let mut current = LayoutStore::default();
    for (workspace_id, space) in legacy.spaces {
        if space.layout.tabs.is_empty() {
            continue;
        }
        let leaf_ids: Vec<String> = space
            .layout
            .tabs
            .iter()
            .flat_map(|tab| tab.leaves().into_iter().map(str::to_string))
            .collect();
        let mut panes = BTreeMap::new();
        for pane_id in leaf_ids {
            let Some(pane) = space.panes.get(&pane_id) else {
                continue;
            };
            panes.insert(
                pane_id,
                PaneRecord {
                    kind: PaneKind::Terminal,
                    chat: None,
                    title: pane.title.clone(),
                    path: None,
                    cwd: pane.cwd.clone(),
                    staged: None,
                    orig_path: None,
                    comparison: false,
                    commit: None,
                    external: false,
                    show_line_timestamps: false,
                    server_session: None,
                },
            );
        }
        current.workspaces.insert(
            workspace_id,
            WorkspaceLayout {
                layout: space.layout,
                panes,
            },
        );
    }
    current
}

fn backup_legacy_files(scope: &Path, backup: &Path) -> Result<(), String> {
    std::fs::create_dir_all(backup).map_err(|error| {
        format!(
            "0.1 compatibility: cannot create backup {}: {error}",
            backup.display()
        )
    })?;
    for name in [LEGACY_STATE_FILE, LEGACY_LAYOUTS_FILE] {
        let source = scope.join(name);
        let target = backup.join(name);
        if source.is_file() && !target.exists() {
            std::fs::copy(&source, &target).map_err(|error| {
                format!(
                    "0.1 compatibility: cannot back up {}: {error}",
                    source.display()
                )
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cobdeck-migration-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn imports_workspaces_and_terminal_layouts() {
        let dir = temp_dir("basic");
        let workspace_root = dir.join("workspace");
        std::fs::create_dir_all(&workspace_root).unwrap();
        std::fs::write(
            dir.join(LEGACY_STATE_FILE),
            format!(
                r#"{{
                    "version": 2,
                    "workspaces": [{{
                        "id": "w2",
                        "name": "workspace",
                        "root": {},
                        "created_at": 1,
                        "show_terminals": false
                    }}],
                    "active_workspace": "w2",
                    "next_id": 3,
                    "sidebar_order": [{{"kind":"workspace","id":"w2"}}],
                    "groups": []
                }}"#,
                serde_json::to_string(&workspace_root).unwrap()
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join(LEGACY_LAYOUTS_FILE),
            format!(
                r#"{{
                    "version": 1,
                    "spaces": {{
                        "w2": {{
                            "layout": {{
                                "tabs": [{{
                                    "id": "t1",
                                    "title": "1",
                                    "root": {{
                                        "type": "split",
                                        "split_id": "s1",
                                        "direction": "row",
                                        "ratio": 0.42,
                                        "first": {{"type":"leaf","pane_id":"p1"}},
                                        "second": {{"type":"leaf","pane_id":"p2"}}
                                    }},
                                    "active_pane": "p2",
                                    "zoomed_pane": null
                                }}],
                                "active_tab": "t1"
                            }},
                            "panes": {{
                                "p1": {{"title":"PowerShell","local":true,"cwd":{},"program":null,"args":[],"ssh":null}},
                                "p2": {{"title":"Shell 2","local":true,"cwd":{},"program":null,"args":[],"ssh":null}}
                            }}
                        }}
                    }}
                }}"#,
                serde_json::to_string(&workspace_root).unwrap(),
                serde_json::to_string(&workspace_root).unwrap()
            ),
        )
        .unwrap();

        assert!(legacy_state_present(&dir));
        let report = migrate_if_needed(&dir).unwrap();
        assert_eq!(
            report,
            MigrationReport {
                scopes: 1,
                workspaces: 1,
                layouts: 1,
            }
        );

        let workspaces = WorkspaceSet::load(&dir.join(CURRENT_WORKSPACES_FILE)).unwrap();
        assert_eq!(workspaces.active_id(), Some("w2"));
        assert_eq!(workspaces.len(), 1);
        let layouts = LayoutStore::load(&dir.join(CURRENT_LAYOUTS_FILE));
        let workspace = &layouts.workspaces["w2"];
        let tab = &workspace.layout.tabs[0];
        assert_eq!(tab.active_pane.as_deref(), Some("p2"));
        assert_eq!(
            workspace.panes["p1"].cwd.as_deref(),
            Some(workspace_root.to_string_lossy().as_ref())
        );
        assert_eq!(workspace.panes["p2"].title, "Shell 2");
        assert!(
            dir.join(BACKUP_DIR)
                .join("local")
                .join("layouts.json")
                .is_file()
        );
        assert!(!legacy_state_present(&dir));
    }

    #[test]
    fn failed_imports_preserve_local_and_remote_sources_for_retry() {
        let dir = tempfile::tempdir().unwrap();
        let remote = dir.path().join("remote").join("dev@example-22");
        std::fs::create_dir_all(&remote).unwrap();
        let local_source = dir.path().join(LEGACY_STATE_FILE);
        let remote_source = remote.join(LEGACY_STATE_FILE);
        let future = br#"{"version":99,"unknown":"retained"}"#;
        std::fs::write(&local_source, b"{bad").unwrap();
        std::fs::write(&remote_source, future).unwrap();
        assert!(migrate_if_needed(dir.path()).is_err());
        assert_eq!(std::fs::read(&local_source).unwrap(), b"{bad");
        assert_eq!(std::fs::read(&remote_source).unwrap(), future);
        for scope in [dir.path(), remote.as_path()] {
            assert!(!scope.join(MIGRATION_MARKER).exists());
            assert!(!scope.join(CURRENT_WORKSPACES_FILE).exists());
        }

        std::fs::write(&local_source, br#"{"version":1,"workspaces":[]}"#).unwrap();
        std::fs::write(
            &remote_source,
            br#"{"version":1,"workspaces":[
            {"id":"w1","name":"app","root":"/srv/app","created_at":1},
            {"id":"w2","name":"bad","root":"../other","created_at":2}
        ]}"#,
        )
        .unwrap();
        let report = migrate_if_needed(dir.path()).unwrap();
        assert_eq!(report.workspaces, 2);
        let restored = WorkspaceSet::load_readonly(&remote.join(CURRENT_WORKSPACES_FILE)).unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored.get("w1").unwrap().remote_root(), Some("/srv/app"));
        assert_eq!(
            std::fs::read(
                dir.path()
                    .join(BACKUP_DIR)
                    .join("local")
                    .join(LEGACY_STATE_FILE)
            )
            .unwrap(),
            b"{bad"
        );
    }

    #[test]
    fn importing_twice_is_a_no_op() {
        let dir = temp_dir("idempotent");
        std::fs::write(
            dir.join(LEGACY_STATE_FILE),
            r#"{"version":1,"workspaces":[],"active_workspace":null,"next_id":1}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(LEGACY_LAYOUTS_FILE),
            r#"{"version":1,"spaces":{}}"#,
        )
        .unwrap();

        assert_eq!(migrate_if_needed(&dir).unwrap().scopes, 1);
        assert_eq!(migrate_if_needed(&dir).unwrap(), MigrationReport::default());
    }

    /// The repository keeps a real 0.1 state sample for compatibility checks.
    /// It is optional so the test remains portable when that local fixture is
    /// absent.
    #[test]
    fn imports_the_repository_0_1_sample() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp/.cobdeck");
        if !sample.join(LEGACY_STATE_FILE).is_file() {
            return;
        }
        let dir = temp_dir("sample");
        copy_json_tree(&sample, &dir);

        let report = migrate_if_needed(&dir).unwrap();
        assert_eq!(report.workspaces, 4);
        assert_eq!(report.layouts, 4);
        let workspaces = WorkspaceSet::load(&dir.join(CURRENT_WORKSPACES_FILE)).unwrap();
        assert_eq!(workspaces.active_id(), Some("w2"));
        let layouts = LayoutStore::load(&dir.join(CURRENT_LAYOUTS_FILE));
        assert_eq!(layouts.workspaces.len(), 1);
        assert_eq!(
            layouts.workspaces["w2"].layout.tabs.len(),
            3,
            "the sample's three terminal tabs survive"
        );
        assert_eq!(
            layouts.workspaces["w2"].panes.len(),
            7,
            "the sample's seven local terminal panes survive"
        );

        let remote = dir
            .join("remote")
            .join("root@123.57.46.125-22")
            .join(CURRENT_LAYOUTS_FILE);
        let remote_layouts = LayoutStore::load(&remote);
        assert_eq!(remote_layouts.workspaces["w2"].layout.tabs.len(), 1);
        assert_eq!(remote_layouts.workspaces["w2"].panes.len(), 2);
    }

    fn copy_json_tree(source: &Path, target: &Path) {
        std::fs::create_dir_all(target).unwrap();
        for entry in std::fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let source_path = entry.path();
            let target_path = target.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_json_tree(&source_path, &target_path);
            } else if source_path.extension().is_some_and(|ext| ext == "json") {
                std::fs::copy(source_path, target_path).unwrap();
            }
        }
    }
}
