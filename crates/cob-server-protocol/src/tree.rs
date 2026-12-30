//! Session layout protocol. Terminal streams retain their v1 wire names.
use cob_layout::Layout;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const CAPABILITY_TREE: &str = "tree";
pub const METHOD_TREE_RENAME: &str = "tree.renameWorkspace";
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TreeRename {
    pub workspace_id: String,
    pub name: String,
}

pub const METHOD_TREE_ATTACH: &str = "tree.attach";
pub const METHOD_TREE_UPDATE: &str = "tree.update";
pub const METHOD_TREE_DELETE: &str = "tree.deleteWorkspace";
pub const METHOD_TREE_DETACH: &str = "tree.detachWorkspace";
pub const METHOD_TREE_RETENTION: &str = "tree.retention";
pub const TOPIC_TREE_CHANGED: &str = "tree.changed";
pub const DEFAULT_SESSION: &str = "default";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub session_id: String,
    pub revision: u64,
    pub idle_days: u32,
    pub workspaces: Vec<WorkspaceSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    pub id: String,
    pub root: String,
    pub name: String,
    pub attached: bool,
    pub last_active_at: u64,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<WorkspaceLayout>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TreeAttach {
    pub session_id: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TreeUpdate {
    pub workspace_id: String,
    pub expected_revision: u64,
    pub layout: WorkspaceLayout,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TreeRetention {
    pub idle_days: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneKind {
    Terminal,
    Chat,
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

/// Restoring this reference must not start a process or submit a prompt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatRecord {
    pub agent: String,
    pub history_id: String,
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneRecord {
    pub kind: PaneKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<ChatRecord>,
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
    pub fn chat(title: impl Into<String>, chat: ChatRecord) -> Self {
        Self {
            kind: PaneKind::Chat,
            chat: Some(chat),
            cwd: None,
            ..Self::terminal(title, "")
        }
    }

    pub fn terminal(title: impl Into<String>, cwd: impl Into<String>) -> Self {
        Self {
            kind: PaneKind::Terminal,
            chat: None,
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

    pub fn server_session(&self) -> Option<&ServerSessionIdentity> {
        self.server_session.as_ref()
    }

    pub fn editor(title: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            kind: PaneKind::Editor,
            chat: None,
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
            chat: None,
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
            chat: None,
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
            chat: None,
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
            chat: None,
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
