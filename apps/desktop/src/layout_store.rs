//! Persisted terminal layouts for the 1.0 shell.
//!
//! Layout data is isolated from 0.x and from the workspace registry. A broken
//! layout file therefore costs the user their pane arrangement, not their
//! workspace list: this loader returns an empty store and the caller creates
//! one fresh terminal tab.

use std::collections::BTreeMap;
use std::path::Path;

use cob_layout::Layout;
use serde::{Deserialize, Serialize};

pub const LAYOUT_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_SIDEBAR_WIDTH: f32 = 255.0;
pub const MIN_SIDEBAR_WIDTH: f32 = 200.0;
pub const MAX_SIDEBAR_WIDTH: f32 = 480.0;
pub const DEFAULT_TOOL_WIDTH: f32 = 330.0;
pub const MIN_TOOL_WIDTH: f32 = 240.0;
pub const MAX_TOOL_WIDTH: f32 = 560.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneKind {
    Terminal,
    Editor,
    Diff,
}

/// Identity of the authoritative `cobdeck-server` session backing a terminal
/// pane. Only the identity survives a restart; mirror frames and resume state
/// stay runtime-only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSessionIdentity {
    pub session_id: String,
    #[serde(default)]
    pub label: String,
}

impl ServerSessionIdentity {
    pub fn new(session_id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            label: label.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneRecord {
    pub kind: PaneKind,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Diff tabs: whether the shown side is the index (`true`) or the working
    /// tree (`false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged: Option<bool>,
    /// Diff tabs for renames: the path on the other side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orig_path: Option<String>,
    /// Diff tabs that compare two selected files instead of reading a Git
    /// diff. `orig_path` is the left side and `path` is the right side.
    #[serde(default, skip_serializing_if = "is_false")]
    pub comparison: bool,
    /// Diff tabs that show one commit (`git show`) instead of a file diff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// A local file opened outside the workspace. Its backend is restored at
    /// the file's parent instead of the workspace root.
    #[serde(default, skip_serializing_if = "is_false")]
    pub external: bool,
    /// Per-terminal wall-clock gutter preference. Missing in older layouts and
    /// intentionally independent of the preference for future terminals.
    #[serde(default, skip_serializing_if = "is_false")]
    pub show_line_timestamps: bool,
    /// Remote terminal: the server session identity to re-attach after a
    /// desktop restart. Missing in older layouts and never stores frame data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_session: Option<ServerSessionIdentity>,
}

impl PaneRecord {
    pub fn terminal(title: impl Into<String>, cwd: impl Into<String>) -> Self {
        Self {
            kind: PaneKind::Terminal,
            title: title.into(),
            path: None,
            cwd: Some(cwd.into()),
            staged: None,
            orig_path: None,
            comparison: false,
            commit: None,
            external: false,
            show_line_timestamps: false,
            server_session: None,
        }
    }

    pub fn with_line_timestamps(mut self, show: bool) -> Self {
        self.show_line_timestamps = show;
        self
    }

    pub fn with_server_session(
        mut self,
        session_id: impl Into<String>,
        label: impl Into<String>,
    ) -> Self {
        self.set_server_session(session_id, label);
        self
    }

    pub fn set_server_session(&mut self, session_id: impl Into<String>, label: impl Into<String>) {
        self.server_session = Some(ServerSessionIdentity::new(session_id, label));
    }

    pub fn clear_server_session(&mut self) {
        self.server_session = None;
    }

    pub fn server_session(&self) -> Option<&ServerSessionIdentity> {
        self.server_session.as_ref()
    }

    pub fn editor(title: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            kind: PaneKind::Editor,
            title: title.into(),
            path: Some(path.into()),
            cwd: None,
            staged: None,
            orig_path: None,
            comparison: false,
            commit: None,
            external: false,
            show_line_timestamps: false,
            server_session: None,
        }
    }

    pub fn external_editor(title: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            kind: PaneKind::Editor,
            title: title.into(),
            path: Some(path.into()),
            cwd: None,
            staged: None,
            orig_path: None,
            comparison: false,
            commit: None,
            external: true,
            show_line_timestamps: false,
            server_session: None,
        }
    }

    pub fn diff(
        title: impl Into<String>,
        path: impl Into<String>,
        staged: bool,
        orig_path: Option<String>,
    ) -> Self {
        Self {
            kind: PaneKind::Diff,
            title: title.into(),
            path: Some(path.into()),
            cwd: None,
            staged: Some(staged),
            orig_path,
            comparison: false,
            commit: None,
            external: false,
            show_line_timestamps: false,
            server_session: None,
        }
    }

    pub fn comparison(
        title: impl Into<String>,
        left_path: impl Into<String>,
        right_path: impl Into<String>,
    ) -> Self {
        Self {
            kind: PaneKind::Diff,
            title: title.into(),
            path: Some(right_path.into()),
            cwd: None,
            staged: None,
            orig_path: Some(left_path.into()),
            comparison: true,
            commit: None,
            external: false,
            show_line_timestamps: false,
            server_session: None,
        }
    }

    pub fn commit(title: impl Into<String>, revision: impl Into<String>) -> Self {
        Self {
            kind: PaneKind::Diff,
            title: title.into(),
            path: None,
            cwd: None,
            staged: None,
            orig_path: None,
            comparison: false,
            commit: Some(revision.into()),
            external: false,
            show_line_timestamps: false,
            server_session: None,
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceLayout {
    pub layout: Layout,
    #[serde(default)]
    pub panes: BTreeMap<String, PaneRecord>,
}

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
    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = std::fs::read(path) else {
            return Self::default();
        };
        let Ok(mut store) = serde_json::from_slice::<Self>(&bytes) else {
            log::warn!("1.0 layouts: ignoring unreadable {}", path.display());
            return Self::default();
        };
        if store.version != LAYOUT_SCHEMA_VERSION {
            log::warn!(
                "1.0 layouts: ignoring schema {}, expected {}",
                store.version,
                LAYOUT_SCHEMA_VERSION
            );
            return Self::default();
        }
        store.sidebar = store.sidebar.clamped();
        store.tool = store.tool.clamped();
        // `Layout` normalizes its own tab, pane, split and active ids during
        // deserialization. Drop entries with no tab left after that repair.
        store
            .workspaces
            .retain(|_, workspace| !workspace.layout.tabs.is_empty());
        store
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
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
        let mut disk = Self::load(path);
        for id in removed {
            disk.workspaces.remove(id);
        }
        for (id, layout) in live {
            disk.workspaces.insert(id.clone(), layout.clone());
        }
        disk.sidebar = self.sidebar;
        disk.tool = self.tool;
        disk.save(path)?;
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
