//! Persisted terminal layouts for the 1.0 shell.
//!
//! Layout data is isolated from 0.x and from the workspace registry. A broken
//! layout file therefore costs the user their pane arrangement, not their
//! workspace list: this loader returns an empty store and the caller creates
//! one fresh terminal tab.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const LAYOUT_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_SIDEBAR_WIDTH: f32 = 255.0;
pub const MIN_SIDEBAR_WIDTH: f32 = 200.0;
pub const MAX_SIDEBAR_WIDTH: f32 = 480.0;
pub const DEFAULT_TOOL_WIDTH: f32 = 330.0;
pub const MIN_TOOL_WIDTH: f32 = 240.0;
pub const MAX_TOOL_WIDTH: f32 = 560.0;

pub use cob_server_protocol::{PaneKind, PaneRecord, ServerSessionIdentity, WorkspaceLayout};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarDockLayout {
    #[serde(default = "default_sidebar_width")]
    pub width: f32,
}

fn default_sidebar_width() -> f32 {
    DEFAULT_SIDEBAR_WIDTH
}

impl Default for SidebarDockLayout {
    fn default() -> Self {
        Self {
            width: DEFAULT_SIDEBAR_WIDTH,
        }
    }
}

impl SidebarDockLayout {
    pub fn clamped(mut self) -> Self {
        self.width = self.width.clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDockLayout {
    #[serde(default = "default_tool_width")]
    pub width: f32,
    #[serde(default = "default_true")]
    pub visible: bool,
}

fn default_tool_width() -> f32 {
    DEFAULT_TOOL_WIDTH
}

fn default_true() -> bool {
    true
}

impl Default for ToolDockLayout {
    fn default() -> Self {
        Self {
            width: DEFAULT_TOOL_WIDTH,
            visible: true,
        }
    }
}

impl ToolDockLayout {
    pub fn clamped(mut self) -> Self {
        self.width = self.width.clamp(MIN_TOOL_WIDTH, MAX_TOOL_WIDTH);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayoutStore {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    #[serde(default)]
    pub sidebar: SidebarDockLayout,
    #[serde(default)]
    pub tool: ToolDockLayout,
    #[serde(default)]
    pub workspaces: BTreeMap<String, WorkspaceLayout>,
}

fn default_schema_version() -> u32 {
    LAYOUT_SCHEMA_VERSION
}

impl Default for LayoutStore {
    fn default() -> Self {
        Self {
            version: LAYOUT_SCHEMA_VERSION,
            sidebar: SidebarDockLayout::default(),
            tool: ToolDockLayout::default(),
            workspaces: BTreeMap::new(),
        }
    }
}

impl LayoutStore {
    /// Reads may target a legacy fallback shared with another build. Only
    /// recover an invalid file when this process actually needs to replace it.
    pub fn load(path: &Path) -> Self {
        Self::read(path).unwrap_or_else(|error| {
            log::warn!("1.0 layouts: cannot load {}: {error}", path.display());
            Self::default()
        })
    }

    fn read(path: &Path) -> io::Result<Self> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let mut store: Self = serde_json::from_slice(&bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "malformed layout data"))?;
        if store.version != LAYOUT_SCHEMA_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "layout schema {}, expected {LAYOUT_SCHEMA_VERSION}",
                    store.version
                ),
            ));
        }
        store.sidebar = store.sidebar.clamped();
        store.tool = store.tool.clamped();
        // `Layout` normalizes its own tab, pane, split and active ids during
        // deserialization. Drop entries with no tab left after that repair.
        store
            .workspaces
            .retain(|_, workspace| !workspace.layout.tabs.is_empty());
        Ok(store)
    }

    fn read_for_write(path: &Path) -> Result<Self, String> {
        match Self::read(path) {
            Ok(store) => Ok(store),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                let backup = cob_persist::move_aside(path)
                    .map_err(|error| format!("cannot preserve {}: {error}", path.display()))?;
                log::warn!("1.0 layouts: {error}, moved to {}", backup.display());
                Ok(Self::default())
            }
            Err(error) => Err(format!("cannot read {}: {error}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        Self::read_for_write(path)?;
        self.write(path)
    }

    fn write(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        cob_persist::write_atomic(path, &bytes).map_err(|error| error.to_string())
    }

    /// Merge layouts for workspaces that are live in this process. Entries for
    /// workspaces that have not been opened yet must survive a save.
    pub fn update_open_workspaces(
        &mut self,
        opened: impl IntoIterator<Item = (String, WorkspaceLayout)>,
    ) {
        for (id, layout) in opened {
            self.workspaces.insert(id, layout);
        }
    }

    /// Write the live layouts over a fresh read of `path`.
    ///
    /// Only the workspaces this window has open are replaced and only the ids
    /// in `removed` are dropped, so a second window's layouts survive instead
    /// of being erased by a whole-file write. This is what "move workspace to
    /// a new window" needs: the old window hands the layout to the new one
    /// without deleting it from disk.
    pub fn save_merged(
        &mut self,
        path: &Path,
        live: &BTreeMap<String, WorkspaceLayout>,
        removed: &[String],
    ) -> Result<(), String> {
        let mut disk = Self::read_for_write(path)?;
        for id in removed {
            disk.workspaces.remove(id);
        }
        for (id, layout) in live {
            disk.workspaces.insert(id.clone(), layout.clone());
        }
        disk.sidebar = self.sidebar;
        disk.tool = self.tool;
        disk.write(path)?;
        self.workspaces = disk.workspaces;
        self.sidebar = disk.sidebar;
        self.tool = disk.tool;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cob_layout::{Layout, TabLayout};

    #[test]
    fn round_trip_keeps_layouts_and_pane_metadata() {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "shell", "p1"));
        let mut panes = BTreeMap::new();
        panes.insert(
            "p1".to_string(),
            PaneRecord::terminal("PowerShell", "D:/work").with_line_timestamps(true),
        );
        let store = LayoutStore {
            workspaces: BTreeMap::from([("w1".to_string(), WorkspaceLayout { layout, panes })]),
            sidebar: SidebarDockLayout { width: 312.0 },
            tool: ToolDockLayout {
                width: 401.0,
                visible: false,
            },
            ..LayoutStore::default()
        };
        let bytes = serde_json::to_vec(&store).unwrap();
        let restored: LayoutStore = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(restored, store);
        assert!(
            restored.workspaces["w1"].panes["p1"].show_line_timestamps,
            "per-terminal timestamp choices must survive restart"
        );
    }

    #[test]
    fn four_remote_workspaces_keep_one_hundred_panes_across_reload() {
        let path = temp_layouts_path("remote-100");
        let mut store = LayoutStore::default();
        for workspace in 0..4 {
            let mut layout = Layout::new();
            let mut panes = BTreeMap::new();
            for pane in 0..25 {
                let pane_id = format!("w{workspace}-p{pane}");
                layout.add_tab(TabLayout::new(
                    format!("t{workspace}-{pane}"),
                    format!("Terminal {pane}"),
                    pane_id.clone(),
                ));
                panes.insert(
                    pane_id,
                    PaneRecord::terminal(
                        format!("Terminal {pane}"),
                        format!("/srv/workspace-{workspace}"),
                    ),
                );
            }
            store
                .workspaces
                .insert(format!("w{workspace}"), WorkspaceLayout { layout, panes });
        }
        store.save(&path).unwrap();

        let restored = LayoutStore::load(&path);
        let _ = std::fs::remove_file(path);
        assert_eq!(restored.workspaces.len(), 4);
        assert_eq!(
            restored
                .workspaces
                .values()
                .map(|workspace| workspace.panes.len())
                .sum::<usize>(),
            100
        );
        for workspace in 0..4 {
            let workspace_id = format!("w{workspace}");
            let restored = &restored.workspaces[&workspace_id];
            assert_eq!(restored.layout.tabs.len(), 25);
            assert_eq!(restored.panes.len(), 25);
            let expected_cwd = format!("/srv/workspace-{workspace}");
            assert!(restored.panes.values().all(|pane| {
                pane.kind == PaneKind::Terminal
                    && pane.cwd.as_deref() == Some(expected_cwd.as_str())
            }));
        }
    }

    #[test]
    fn tool_width_is_clamped_and_missing_fields_use_defaults() {
        let mut store: LayoutStore = serde_json::from_str(
            r#"{
                "version": 1,
                "tool": {"width": 10.0},
                "workspaces": {}
            }"#,
        )
        .unwrap();
        store.tool = store.tool.clamped();
        assert_eq!(store.tool.width, MIN_TOOL_WIDTH);
        assert!(store.tool.visible);
        assert_eq!(store.sidebar, SidebarDockLayout::default());
    }

    #[test]
    fn external_editor_records_round_trip() {
        let record = PaneRecord::external_editor("outside.txt", "D:/outside.txt");
        let bytes = serde_json::to_vec(&record).unwrap();
        let restored: PaneRecord = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(restored, record);
        assert!(restored.external);
    }

    #[test]
    fn server_session_identity_round_trips_without_frame_state() {
        let record = PaneRecord::terminal("shell", "/srv/work")
            .with_server_session("session-42", "tester@example");
        let bytes = serde_json::to_vec(&record).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["server_session"]["session_id"], "session-42");
        assert_eq!(value["server_session"]["label"], "tester@example");
        assert!(
            value.get("frame").is_none() && value.get("generation").is_none(),
            "layouts must persist identity only, not mirror frame state"
        );

        let restored: PaneRecord = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(restored, record);
        assert_eq!(
            restored.server_session(),
            Some(&ServerSessionIdentity::new("session-42", "tester@example"))
        );
    }

    #[test]
    fn old_pane_records_without_server_session_load_as_none() {
        let record: PaneRecord =
            serde_json::from_str(r#"{"kind":"terminal","title":"shell","cwd":"/srv/work"}"#)
                .unwrap();
        assert_eq!(record.server_session, None);
        assert!(record.server_session().is_none());

        let value = serde_json::to_value(&record).unwrap();
        assert!(
            value.get("server_session").is_none(),
            "records without an identity keep the old JSON shape"
        );
    }

    #[test]
    fn commit_records_round_trip() {
        let record = PaneRecord::commit("提交 abc1234", "abc1234");
        let bytes = serde_json::to_vec(&record).unwrap();
        let restored: PaneRecord = serde_json::from_slice(&bytes).unwrap();

        assert_eq!(restored, record);
        assert_eq!(restored.commit.as_deref(), Some("abc1234"));
    }

    #[test]
    fn file_comparison_records_round_trip_with_both_sides() {
        let record = PaneRecord::comparison("a.txt ↔ b.txt", "src/a.txt", "src/b.txt");
        let bytes = serde_json::to_vec(&record).unwrap();
        let restored: PaneRecord = serde_json::from_slice(&bytes).unwrap();

        assert_eq!(restored, record);
        assert!(restored.comparison);
        assert_eq!(restored.orig_path.as_deref(), Some("src/a.txt"));
        assert_eq!(restored.path.as_deref(), Some("src/b.txt"));
    }

    #[test]
    fn sidebar_width_is_clamped_when_loaded_from_disk() {
        let mut store: LayoutStore = serde_json::from_str(
            r#"{
                "version": 1,
                "sidebar": {"width": 9999.0},
                "workspaces": {}
            }"#,
        )
        .unwrap();
        store.sidebar = store.sidebar.clamped();
        assert_eq!(store.sidebar.width, MAX_SIDEBAR_WIDTH);
    }

    #[test]
    fn empty_layouts_are_dropped_without_touching_other_entries() {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "shell", "p1"));
        let mut store = LayoutStore::default();
        store.workspaces.insert(
            "good".into(),
            WorkspaceLayout {
                layout,
                panes: BTreeMap::new(),
            },
        );
        store.workspaces.insert(
            "empty".into(),
            WorkspaceLayout {
                layout: Layout::new(),
                panes: BTreeMap::new(),
            },
        );
        store
            .workspaces
            .retain(|_, workspace| !workspace.layout.tabs.is_empty());
        assert!(store.workspaces.contains_key("good"));
        assert!(!store.workspaces.contains_key("empty"));
    }

    #[test]
    fn a_corrupt_file_falls_back_to_an_empty_store() {
        let path = std::env::temp_dir().join(format!(
            "cobdeck-layouts-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, b"{ this is not a layout").unwrap();
        let store = LayoutStore::load(&path);
        let _ = std::fs::remove_file(path);
        assert!(store.workspaces.is_empty());
        assert_eq!(store.sidebar, SidebarDockLayout::default());
        assert_eq!(store.tool, ToolDockLayout::default());
    }

    fn temp_layouts_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "cobdeck-layouts-{name}-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn shell_layout(title: &str) -> WorkspaceLayout {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", title, "p1"));
        WorkspaceLayout {
            layout,
            panes: BTreeMap::new(),
        }
    }

    #[test]
    fn malformed_and_unsupported_layouts_survive_direct_and_merged_saves() {
        for bytes in [b"{bad".as_slice(), br#"{"version":99,"future":true}"#] {
            for merge in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("layouts.json");
                std::fs::write(&path, bytes).unwrap();
                let mut store = LayoutStore::load(&path);
                assert_eq!(store, LayoutStore::default());
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
                store.sidebar.width = 330.0;
                if merge {
                    store.save_merged(&path, &BTreeMap::new(), &[]).unwrap();
                } else {
                    store.save(&path).unwrap();
                }
                assert_eq!(LayoutStore::load(&path), store);
                let backup = dir
                    .path()
                    .read_dir()
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .find(|candidate| *candidate != path)
                    .unwrap();
                assert_eq!(std::fs::read(backup).unwrap(), bytes);
            }
        }
    }

    #[test]
    fn a_failed_merge_read_keeps_pending_layouts_and_the_original_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("layouts.json");
        std::fs::create_dir(&path).unwrap();
        let mut store = LayoutStore::default();
        store.workspaces.insert("open".into(), shell_layout("open"));
        let before = store.clone();
        assert!(
            store
                .save_merged(&path, &BTreeMap::new(), &["open".into()])
                .is_err()
        );
        assert_eq!(store, before);
        assert!(path.is_dir());
    }

    #[test]
    fn a_stale_window_does_not_restore_a_removed_layout_or_drop_new_ones() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("layouts.json");
        let mut first = LayoutStore::default();
        first.workspaces.insert("gone".into(), shell_layout("gone"));
        first.save(&path).unwrap();
        let mut second = LayoutStore::load(&path);
        first
            .save_merged(
                &path,
                &BTreeMap::from([("fresh".into(), shell_layout("fresh"))]),
                &["gone".into()],
            )
            .unwrap();
        second
            .save_merged(
                &path,
                &BTreeMap::from([("local".into(), shell_layout("local"))]),
                &[],
            )
            .unwrap();
        assert_eq!(LayoutStore::load(&path), second);
        assert!(second.workspaces.contains_key("fresh"));
        assert!(second.workspaces.contains_key("local"));
        assert!(!second.workspaces.contains_key("gone"));
    }

    #[test]
    fn save_merged_keeps_other_windows_and_applies_removals() {
        let path = temp_layouts_path("merge");
        let mut disk = LayoutStore::default();
        disk.workspaces.insert("keep".into(), shell_layout("keep"));
        disk.workspaces.insert("drop".into(), shell_layout("drop"));
        disk.workspaces.insert("live".into(), shell_layout("old"));
        disk.save(&path).unwrap();

        let mut store = LayoutStore::load(&path);
        store.sidebar.width = 350.0;
        let live = BTreeMap::from([
            ("live".to_string(), shell_layout("new")),
            ("added".to_string(), shell_layout("added")),
        ]);
        store
            .save_merged(&path, &live, &["drop".to_string()])
            .unwrap();

        let reread = LayoutStore::load(&path);
        let _ = std::fs::remove_file(&path);
        assert!(reread.workspaces.contains_key("keep"));
        assert!(!reread.workspaces.contains_key("drop"));
        assert_eq!(
            reread.workspaces["live"].layout.tabs[0].title,
            "new".to_string()
        );
        assert!(reread.workspaces.contains_key("added"));
        assert_eq!(reread.sidebar.width, 350.0);
        // The in-memory store now mirrors the merged file.
        assert_eq!(store.workspaces, reread.workspaces);
    }

    #[test]
    fn saving_open_workspaces_keeps_layouts_for_unopened_workspaces() {
        let mut layout = Layout::new();
        layout.add_tab(TabLayout::new("t1", "shell", "p1"));
        let mut store = LayoutStore::default();
        store.workspaces.insert(
            "saved".into(),
            WorkspaceLayout {
                layout: layout.clone(),
                panes: BTreeMap::new(),
            },
        );
        store.update_open_workspaces([(
            "opened".into(),
            WorkspaceLayout {
                layout,
                panes: BTreeMap::new(),
            },
        )]);
        assert!(store.workspaces.contains_key("saved"));
        assert!(store.workspaces.contains_key("opened"));
    }
}
