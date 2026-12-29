//! Workspace list, root validation and small JSON state store.
//!
//! A workspace is a local directory for now. The type is deliberately separate
//! from GPUI so remote workspaces can be added without touching the shell.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// 2 added `sidebar_order` and `groups`. A build that only knows version 1
/// must not load a version-2 file: it would silently drop the group fields and
/// the next save would erase them. `load` backs the file up instead.
pub const STATE_VERSION: u32 = 2;

/// A remote workspace root is an absolute POSIX path with no `..` segment.
fn is_remote_root(root: &Path) -> bool {
    let text = root.to_string_lossy();
    text.starts_with('/') && !text.split('/').any(|part| part == "..")
}

/// A named, collapsible group of workspaces inside one host's sidebar list.
///
/// Membership is stored on the group and ordered, so moving a workspace inside
/// a group and dragging it to another group are both a membership edit; the
/// sidebar never has to infer a group's contents from row positions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceGroup {
    pub id: String,
    pub name: String,
    /// A collapsed group hides its members but keeps them in `members`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub collapsed: bool,
    #[serde(default)]
    members: Vec<String>,
}

impl WorkspaceGroup {
    /// Member workspace ids in paint order.
    pub fn members(&self) -> &[String] {
        &self.members
    }
}

/// One node of the sidebar's top-level order: a workspace row or a group row.
/// The workspace rows inside a group belong to the group, so they are not
/// siblings of its node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SidebarNode {
    Workspace { id: String },
    Group { id: String },
}

impl SidebarNode {
    pub fn id(&self) -> &str {
        match self {
            Self::Workspace { id } | Self::Group { id } => id,
        }
    }

    pub fn is_group(&self) -> bool {
        matches!(self, Self::Group { .. })
    }
}

/// Where a workspace sits in the sidebar tree.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Container {
    TopLevel,
    Group(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    /// Optional user-facing label shown next to the workspace name. Unlike
    /// `name`, which comes from the folder, the tag is chosen by the user and
    /// makes two workspaces with the same folder name distinguishable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
    /// The root path. Private because its meaning depends on `remote`: a local
    /// root is an `OS` path, a remote root is a POSIX string. Use
    /// [`Workspace::local_root`] or [`Workspace::remote_root`] instead of
    /// treating every root as a local `Path`.
    #[serde(default)]
    root: PathBuf,
    /// True for a root that lives on an SSH host. Local state files omit the
    /// field; remote state files write it, and `WorkspaceSet::load_remote`
    /// also forces it so old remote files keep working.
    #[serde(default, skip_serializing_if = "is_false")]
    remote: bool,
    pub created_at: u64,
    /// List ordinary terminal panes in the sidebar. Off by default: the
    /// sidebar is an agent monitor, and terminals only appear when the user
    /// turns this on for the workspace.
    #[serde(default)]
    pub show_terminals: bool,
    /// Manual sidebar order for session rows, identified by pane id. This is
    /// independent of the terminal layout: dragging a row must not move a
    /// pane out of its split, and new panes that are not listed yet follow in
    /// layout order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    session_order: Vec<String>,
    /// Whether the user explicitly closed this workspace. A closed workspace
    /// keeps its sidebar row and saved layout but has no live panes; opening
    /// it attaches its remote sessions again.
    #[serde(default, skip_serializing_if = "is_false")]
    closed: bool,
    /// Unix seconds when the workspace was last explicitly opened/activated.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    last_opened_at: u64,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

impl Workspace {
    pub fn new_local(id: impl Into<String>, root: PathBuf) -> Self {
        let name = root
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("workspace")
            .to_string();
        Self {
            id: id.into(),
            name,
            tag: None,
            root,
            remote: false,
            created_at: now_secs(),
            show_terminals: false,
            session_order: Vec::new(),
            closed: false,
            last_opened_at: 0,
        }
    }

    /// A workspace whose root is an absolute POSIX path on an SSH host. The
    /// root is stored in the same field as a local folder because the remote
    /// window never mixes the two lists; the string is kept verbatim apart
    /// from separator normalisation.
    pub fn new_remote(id: impl Into<String>, root: impl Into<String>) -> Self {
        let root = root.into();
        let name = root
            .rsplit('/')
            .find(|part| !part.is_empty())
            .unwrap_or("/")
            .to_string();
        Self {
            id: id.into(),
            name,
            tag: None,
            root: PathBuf::from(root),
            remote: true,
            created_at: now_secs(),
            show_terminals: false,
            session_order: Vec::new(),
            closed: false,
            last_opened_at: 0,
        }
    }

    /// The local folder, or `None` when this workspace lives on an SSH host.
    pub fn local_root(&self) -> Option<&Path> {
        (!self.remote).then_some(self.root.as_path())
    }

    /// The POSIX root on the SSH host, or `None` for a local workspace.
    pub fn remote_root(&self) -> Option<&str> {
        if self.remote {
            self.root.to_str()
        } else {
            None
        }
    }

    /// The root as a string, for display and containment checks. Never use
    /// the result as a local `Path` for a remote workspace.
    pub fn root_display(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }

    pub fn is_remote(&self) -> bool {
        self.remote
    }

    /// Optional label chosen by the user to distinguish same-named roots.
    pub fn tag(&self) -> Option<&str> {
        self.tag.as_deref()
    }

    /// Stable pane ids in the order the session sidebar should paint them.
    pub fn session_order(&self) -> &[String] {
        &self.session_order
    }

    /// Whether the user explicitly closed this workspace.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Unix seconds when the workspace was last opened/activated; `0` for a
    /// workspace never opened since the field was added.
    pub fn last_opened_at(&self) -> u64 {
        self.last_opened_at
    }

    /// Record that the workspace was just opened/activated.
    pub fn mark_opened(&mut self, now_secs: u64) {
        self.closed = false;
        self.last_opened_at = now_secs;
    }

    /// Record recent activity without changing the explicit closed state.
    pub fn touch_opened(&mut self, now_secs: u64) {
        self.last_opened_at = now_secs;
    }
}

#[derive(Debug)]
pub enum WorkspaceError {
    Missing(PathBuf),
    NotDirectory(PathBuf),
    Canonicalize(PathBuf, String),
    /// Remote roots must be absolute POSIX paths without `.`/`..` segments.
    InvalidRemoteRoot(String),
    Io(String),
}

impl std::fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(path) => write!(f, "workspace does not exist: {}", path.display()),
            Self::NotDirectory(path) => {
                write!(f, "workspace is not a directory: {}", path.display())
            }
            Self::Canonicalize(path, error) => {
                write!(f, "cannot resolve {}: {error}", path.display())
            }
            Self::InvalidRemoteRoot(root) => {
                write!(f, "invalid remote workspace path: {root}")
            }
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for WorkspaceError {}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceSet {
    #[serde(default)]
    workspaces: Vec<Workspace>,
    #[serde(default)]
    active_workspace: Option<String>,
    #[serde(default = "default_next_id")]
    next_id: u64,
    /// Top-level sidebar order: workspace rows and group rows interleaved.
    /// Empty in a state file written before groups existed; `normalize_sidebar`
    /// fills it from the workspace order, so an old file loads unchanged.
    #[serde(default)]
    sidebar_order: Vec<SidebarNode>,
    #[serde(default)]
    groups: Vec<WorkspaceGroup>,
}

fn default_next_id() -> u64 {
    1
}

/// Keep local `state.json` files byte-compatible: only remote workspaces write
/// the flag.
fn is_false(value: &bool) -> bool {
    !*value
}

impl Default for WorkspaceSet {
    fn default() -> Self {
        Self {
            workspaces: Vec::new(),
            active_workspace: None,
            next_id: 1,
            sidebar_order: Vec::new(),
            groups: Vec::new(),
        }
    }
}

impl WorkspaceSet {
    pub fn new_default(root: PathBuf) -> Result<Self, WorkspaceError> {
        let mut set = Self::default();
        set.add_local(root)?;
        Ok(set)
    }

    pub fn workspaces(&self) -> &[Workspace] {
        &self.workspaces
    }

    /// Groups of this host's sidebar, in no particular order (the sidebar
    /// order is `sidebar_nodes`).
    pub fn groups(&self) -> &[WorkspaceGroup] {
        &self.groups
    }

    pub fn group(&self, id: &str) -> Option<&WorkspaceGroup> {
        self.groups.iter().find(|group| group.id == id)
    }

    /// Top-level sidebar rows in paint order. A group's members are reachable
    /// through [`WorkspaceGroup::members`].
    pub fn sidebar_nodes(&self) -> &[SidebarNode] {
        &self.sidebar_order
    }

    /// The group a workspace currently belongs to, if any.
    pub fn group_of(&self, workspace_id: &str) -> Option<&str> {
        self.groups
            .iter()
            .find(|group| group.members.iter().any(|id| id == workspace_id))
            .map(|group| group.id.as_str())
    }

    pub fn len(&self) -> usize {
        self.workspaces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.workspaces.is_empty()
    }

    pub fn active_id(&self) -> Option<&str> {
        self.active_workspace.as_deref()
    }

    pub fn active(&self) -> Option<&Workspace> {
        self.active_id()
            .and_then(|id| self.workspaces.iter().find(|workspace| workspace.id == id))
    }

    /// Root of the active workspace when this set belongs to a local window.
    /// A remote set returns `None`, so a POSIX root can never be fed to local
    /// path APIs.
    pub fn active_local_root(&self) -> Option<&Path> {
        self.active().and_then(Workspace::local_root)
    }

    /// Root of the active workspace when this set belongs to a remote window.
    pub fn active_remote_root(&self) -> Option<&str> {
        self.active().and_then(Workspace::remote_root)
    }

    pub fn get(&self, id: &str) -> Option<&Workspace> {
        self.workspaces.iter().find(|workspace| workspace.id == id)
    }

    pub fn activate(&mut self, id: &str) -> bool {
        if self.workspaces.iter().any(|workspace| workspace.id == id) {
            self.active_workspace = Some(id.to_string());
            true
        } else {
            false
        }
    }

    pub fn add_local(&mut self, root: PathBuf) -> Result<Workspace, WorkspaceError> {
        if !root.exists() {
            return Err(WorkspaceError::Missing(root));
        }
        if !root.is_dir() {
            return Err(WorkspaceError::NotDirectory(root));
        }
        let canonical = fs::canonicalize(&root)
            .map_err(|error| WorkspaceError::Canonicalize(root.clone(), error.to_string()))?;
        Ok(self.project_local(canonical))
    }

    /// Match a canonical path reported by our local server, without doing
    /// filesystem work on the window thread.
    pub fn find_projected_local(&self, root: &Path) -> Option<&Workspace> {
        let canonical = simplify_path(root.to_path_buf());
        self.workspaces.iter().find(|workspace| {
            workspace
                .local_root()
                .is_some_and(|root| same_path(root, &canonical))
        })
    }

    /// Insert or activate a directory already resolved by the local server.
    pub fn project_local(&mut self, canonical: PathBuf) -> Workspace {
        if let Some(existing) = self.find_projected_local(&canonical) {
            let existing = existing.clone();
            self.active_workspace = Some(existing.id.clone());
            return existing;
        }

        let canonical = simplify_path(canonical);
        let id = format!("w{}", self.next_id);
        self.next_id += 1;
        let workspace = Workspace::new_local(id.clone(), canonical);
        self.workspaces.push(workspace.clone());
        self.normalize_sidebar();
        self.active_workspace = Some(id);
        workspace
    }

    /// Add or activate a remote workspace root. There is no local filesystem
    /// check: the caller validates the directory over SFTP and passes the
    /// canonical absolute path. Exact string equality (POSIX, case-sensitive)
    /// is what makes two remote folders the same workspace.
    pub fn add_remote(&mut self, root: impl Into<String>) -> Result<Workspace, WorkspaceError> {
        let raw = root.into();
        let root = normalize_remote_root(&raw)
            .ok_or_else(|| WorkspaceError::InvalidRemoteRoot(raw.clone()))?;
        if let Some(existing) = self
            .workspaces
            .iter()
            .find(|workspace| workspace.remote_root() == Some(root.as_str()))
        {
            let existing = existing.clone();
            self.active_workspace = Some(existing.id.clone());
            return Ok(existing);
        }

        let id = format!("w{}", self.next_id);
        self.next_id += 1;
        let workspace = Workspace::new_remote(id.clone(), root);
        self.workspaces.push(workspace.clone());
        self.normalize_sidebar();
        self.active_workspace = Some(id);
        Ok(workspace)
    }

    /// The local workspace rooted at `root`, if one is open. The query is
    /// canonicalized exactly like [`add_local`](Self::add_local) canonicalizes
    /// a new root, so a differently spelled or symlinked path still matches.
    /// The lookup never changes the active workspace.
    pub fn find_local(&self, root: &Path) -> Option<&Workspace> {
        let canonical = fs::canonicalize(root).ok().map(simplify_path);
        let query = canonical.as_deref().unwrap_or(root);
        self.workspaces.iter().find(|workspace| {
            workspace
                .local_root()
                .is_some_and(|stored| same_path(stored, query))
        })
    }

    /// The remote workspace rooted at `root`, if one is open. The query is
    /// normalized exactly like [`add_remote`](Self::add_remote) normalizes a
    /// new root; the active workspace is not changed.
    pub fn find_remote(&self, root: &str) -> Option<&Workspace> {
        let root = normalize_remote_root(root)?;
        self.workspaces
            .iter()
            .find(|workspace| workspace.remote_root() == Some(root.as_str()))
    }

    pub fn remove(&mut self, id: &str) -> Option<Workspace> {
        let index = self
            .workspaces
            .iter()
            .position(|workspace| workspace.id == id)?;
        let removed = self.workspaces.remove(index);
        if self.active_workspace.as_deref() == Some(id) {
            self.active_workspace = self
                .workspaces
                .get(index.saturating_sub(1))
                .or_else(|| self.workspaces.first())
                .map(|workspace| workspace.id.clone());
        }
        self.detach_workspace(id);
        self.normalize_sidebar();
        self.sync_workspace_order();
        Some(removed)
    }

    /// Turn ordinary terminal panes on or off in this workspace's sidebar
    pub fn set_closed(&mut self, id: &str, closed: bool) -> bool {
        if let Some(workspace) = self
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.id == id)
        {
            workspace.closed = closed;
            true
        } else {
            false
        }
    }

    /// Mark a workspace as opened now, clearing any closed state.
    pub fn mark_opened(&mut self, id: &str, now_secs: u64) -> bool {
        if let Some(workspace) = self
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.id == id)
        {
            workspace.mark_opened(now_secs);
            true
        } else {
            false
        }
    }

    /// Record activity for a workspace without clearing its closed state.
    pub fn touch_opened(&mut self, id: &str, now_secs: u64) -> bool {
        if let Some(workspace) = self
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.id == id)
        {
            workspace.touch_opened(now_secs);
            true
        } else {
            false
        }
    }

    /// Turn ordinary terminal panes on or off in this workspace's sidebar
    /// section. Returns whether the workspace exists.
    pub fn set_show_terminals(&mut self, id: &str, show: bool) -> bool {
        if let Some(workspace) = self
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.id == id)
        {
            workspace.show_terminals = show;
            true
        } else {
            false
        }
    }

    /// Set or clear the user-facing workspace tag. Tags are trimmed, capped
    /// and persisted, while an empty value clears the tag.
    pub fn set_tag(&mut self, id: &str, tag: Option<String>) -> bool {
        let Some(workspace) = self
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.id == id)
        else {
            return false;
        };
        workspace.tag = tag
            .map(|tag| tag.trim().chars().take(40).collect::<String>())
            .filter(|tag| !tag.is_empty());
        true
    }

    pub fn rename(&mut self, id: &str, name: impl Into<String>) -> bool {
        let name = name.into();
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        if let Some(workspace) = self
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.id == id)
        {
            workspace.name = name.chars().take(80).collect();
            true
        } else {
            false
        }
    }

    /// Move one workspace immediately before or after another workspace. The
    /// workspace lands in the target's container, so dropping a row onto a
    /// workspace inside a group joins that group. The active workspace is
    /// stored by id, so reordering never changes which folder is selected.
    pub fn move_workspace(
        &mut self,
        workspace_id: &str,
        target_workspace_id: &str,
        after_target: bool,
    ) -> bool {
        if workspace_id == target_workspace_id {
            return false;
        }
        if !self.has_workspace(workspace_id) || !self.has_workspace(target_workspace_id) {
            return false;
        }
        let before = self.sidebar_layout_key();
        self.detach_workspace(workspace_id);
        // Recomputing the target position after the detach keeps the index
        // correct when both rows share one container.
        let inserted = match self.container_of(target_workspace_id) {
            Some(Container::TopLevel) => {
                let Some(index) = self.sidebar_order.iter().position(|node| {
                    matches!(node, SidebarNode::Workspace { id } if id == target_workspace_id)
                }) else {
                    self.reenlist_workspace(workspace_id);
                    self.normalize_sidebar();
                    self.sync_workspace_order();
                    return false;
                };
                let insert = index + usize::from(after_target);
                self.sidebar_order.insert(
                    insert,
                    SidebarNode::Workspace {
                        id: workspace_id.to_string(),
                    },
                );
                true
            }
            Some(Container::Group(group_id)) => {
                let Some(group) = self.groups.iter_mut().find(|group| group.id == group_id) else {
                    self.reenlist_workspace(workspace_id);
                    self.normalize_sidebar();
                    self.sync_workspace_order();
                    return false;
                };
                let Some(index) = group
                    .members
                    .iter()
                    .position(|id| id == target_workspace_id)
                else {
                    self.reenlist_workspace(workspace_id);
                    self.normalize_sidebar();
                    self.sync_workspace_order();
                    return false;
                };
                let insert = index + usize::from(after_target);
                group.members.insert(insert, workspace_id.to_string());
                true
            }
            None => {
                self.reenlist_workspace(workspace_id);
                false
            }
        };
        self.normalize_sidebar();
        self.sync_workspace_order();
        inserted && self.sidebar_layout_key() != before
    }

    /// Append a workspace to a group. Dropping a workspace onto a group row
    /// always appends; dropping it onto a member row positions it with
    /// [`move_workspace`](Self::move_workspace) instead.
    pub fn move_workspace_into_group(&mut self, workspace_id: &str, group_id: &str) -> bool {
        if !self.has_workspace(workspace_id) || self.group(group_id).is_none() {
            return false;
        }
        if self
            .group(group_id)
            .is_some_and(|group| group.members.last().is_some_and(|id| id == workspace_id))
        {
            return false;
        }
        self.detach_workspace(workspace_id);
        let Some(group) = self.groups.iter_mut().find(|group| group.id == group_id) else {
            self.reenlist_workspace(workspace_id);
            return false;
        };
        group.members.push(workspace_id.to_string());
        self.normalize_sidebar();
        self.sync_workspace_order();
        true
    }

    /// Move a workspace out of any group to the end of the ungrouped block.
    /// Dropping a row on the blank part of the list lands here; ungrouped
    /// workspaces always sit above every group.
    pub fn move_workspace_to_top_level(&mut self, workspace_id: &str) -> bool {
        if !self.has_workspace(workspace_id) {
            return false;
        }
        let before = self.sidebar_layout_key();
        self.detach_workspace(workspace_id);
        // The ungrouped block ends where the first group starts.
        let insert = self
            .sidebar_order
            .iter()
            .position(SidebarNode::is_group)
            .unwrap_or(self.sidebar_order.len());
        self.sidebar_order.insert(
            insert,
            SidebarNode::Workspace {
                id: workspace_id.to_string(),
            },
        );
        self.normalize_sidebar();
        self.sync_workspace_order();
        self.sidebar_layout_key() != before
    }

    /// Move a group immediately before or after another group. Groups form a
    /// block below the ungrouped workspaces, so this never interleaves a group
    /// with them.
    pub fn move_group(
        &mut self,
        group_id: &str,
        target_group_id: &str,
        after_target: bool,
    ) -> bool {
        if group_id == target_group_id {
            return false;
        }
        if self.group(group_id).is_none() || self.group(target_group_id).is_none() {
            return false;
        }
        let before = self.sidebar_layout_key();
        self.sidebar_order
            .retain(|node| !matches!(node, SidebarNode::Group { id } if id == group_id));
        let Some(index) = self
            .sidebar_order
            .iter()
            .position(|node| matches!(node, SidebarNode::Group { id } if id == target_group_id))
        else {
            self.sidebar_order.push(SidebarNode::Group {
                id: group_id.to_string(),
            });
            self.normalize_sidebar();
            self.sync_workspace_order();
            return false;
        };
        let insert = index + usize::from(after_target);
        self.sidebar_order.insert(
            insert,
            SidebarNode::Group {
                id: group_id.to_string(),
            },
        );
        self.normalize_sidebar();
        self.sync_workspace_order();
        self.sidebar_layout_key() != before
    }

    /// Create an empty group. The default name is chosen by the caller; an
    /// empty or overlong name falls back to `group`.
    pub fn create_group(&mut self, name: impl Into<String>) -> WorkspaceGroup {
        let id = format!("g{}", self.next_id);
        self.next_id += 1;
        let name: String = name.into().trim().chars().take(80).collect();
        let group = WorkspaceGroup {
            id: id.clone(),
            name: if name.is_empty() {
                "group".to_string()
            } else {
                name
            },
            collapsed: false,
            members: Vec::new(),
        };
        self.groups.push(group.clone());
        self.sidebar_order.push(SidebarNode::Group { id });
        self.normalize_sidebar();
        group
    }

    pub fn rename_group(&mut self, id: &str, name: impl Into<String>) -> bool {
        let name: String = name.into().trim().chars().take(80).collect();
        if name.is_empty() {
            return false;
        }
        let Some(group) = self.groups.iter_mut().find(|group| group.id == id) else {
            return false;
        };
        group.name = name;
        true
    }

    pub fn set_group_collapsed(&mut self, id: &str, collapsed: bool) -> bool {
        let Some(group) = self.groups.iter_mut().find(|group| group.id == id) else {
            return false;
        };
        if group.collapsed == collapsed {
            return false;
        }
        group.collapsed = collapsed;
        true
    }

    /// Dissolve a group: its members become ungrouped workspaces (which sort
    /// above every group) and no workspace is removed.
    pub fn dissolve_group(&mut self, id: &str) -> bool {
        let Some(index) = self.groups.iter().position(|group| group.id == id) else {
            return false;
        };
        let group = self.groups.remove(index);
        let members: Vec<SidebarNode> = group
            .members
            .iter()
            .map(|id| SidebarNode::Workspace { id: id.clone() })
            .collect();
        match self.sidebar_order.iter().position(
            |node| matches!(node, SidebarNode::Group { id: node_id } if node_id == &group.id),
        ) {
            Some(node_index) => {
                self.sidebar_order.splice(node_index..=node_index, members);
            }
            None => self.sidebar_order.extend(members),
        }
        self.normalize_sidebar();
        self.sync_workspace_order();
        true
    }

    /// Replace a workspace's manual session row order. Duplicate ids are
    /// ignored so a malformed or stale state file cannot repeat a row.
    pub fn set_session_order(
        &mut self,
        workspace_id: &str,
        order: impl IntoIterator<Item = String>,
    ) -> bool {
        let Some(workspace) = self
            .workspaces
            .iter_mut()
            .find(|workspace| workspace.id == workspace_id)
        else {
            return false;
        };
        let mut clean = Vec::new();
        for id in order {
            if !id.is_empty() && !clean.iter().any(|existing| existing == &id) {
                clean.push(id);
            }
        }
        workspace.session_order = clean;
        true
    }

    fn has_workspace(&self, id: &str) -> bool {
        self.workspaces.iter().any(|workspace| workspace.id == id)
    }

    /// Where a workspace currently sits: directly in `sidebar_order` or inside
    /// one group's member list.
    fn container_of(&self, workspace_id: &str) -> Option<Container> {
        let in_group = self
            .groups
            .iter()
            .find(|group| group.members.iter().any(|id| id == workspace_id));
        if let Some(group) = in_group {
            return Some(Container::Group(group.id.clone()));
        }
        self.sidebar_order
            .iter()
            .any(|node| matches!(node, SidebarNode::Workspace { id } if id == workspace_id))
            .then_some(Container::TopLevel)
    }

    /// Remove a workspace id from every sidebar container without deleting the
    /// workspace itself. A following insert re-places it; a failure path calls
    /// `reenlist_workspace` to keep it visible.
    fn detach_workspace(&mut self, workspace_id: &str) {
        self.sidebar_order
            .retain(|node| !matches!(node, SidebarNode::Workspace { id } if id == workspace_id));
        for group in &mut self.groups {
            group.members.retain(|id| id != workspace_id);
        }
    }

    fn reenlist_workspace(&mut self, workspace_id: &str) {
        self.sidebar_order.push(SidebarNode::Workspace {
            id: workspace_id.to_string(),
        });
    }

    /// A compact comparable form of the sidebar tree, used to report whether
    /// a move actually changed anything.
    fn sidebar_layout_key(&self) -> Vec<String> {
        let mut key = Vec::with_capacity(self.sidebar_order.len());
        for node in &self.sidebar_order {
            match node {
                SidebarNode::Workspace { id } => key.push(format!("w:{id}")),
                SidebarNode::Group { id } => {
                    key.push(format!("g:{id}"));
                    if let Some(group) = self.group(id) {
                        for member in &group.members {
                            key.push(format!("m:{member}"));
                        }
                    }
                }
            }
        }
        key
    }

    /// Restore the sidebar invariants after any edit or load: every group and
    /// workspace appears at most once, group members exist, nothing is lost by
    /// a malformed or partially merged state file, and every **ungrouped
    /// workspace sorts above every group**.
    fn normalize_sidebar(&mut self) {
        // Groups: drop empty/duplicate ids, first occurrence wins.
        let mut seen = std::collections::HashSet::new();
        self.groups
            .retain(|group| !group.id.is_empty() && seen.insert(group.id.clone()));

        let workspace_ids: std::collections::HashSet<String> =
            self.workspaces.iter().map(|w| w.id.clone()).collect();
        let group_ids: std::collections::HashSet<String> =
            self.groups.iter().map(|g| g.id.clone()).collect();

        // A workspace belongs to the first group that names it.
        let mut placed: std::collections::HashSet<String> = std::collections::HashSet::new();
        for group in &mut self.groups {
            let mut members = Vec::new();
            for id in &group.members {
                if workspace_ids.contains(id) && placed.insert(id.clone()) {
                    members.push(id.clone());
                }
            }
            group.members = members;
        }

        let mut seen_groups: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut seen_workspaces: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        // Ungrouped workspaces and groups are collected separately: the paint
        // order is always every ungrouped workspace, then every group.
        let mut workspace_nodes: Vec<SidebarNode> = Vec::new();
        let mut group_nodes: Vec<SidebarNode> = Vec::new();
        for node in &self.sidebar_order {
            match node {
                SidebarNode::Group { id } => {
                    if group_ids.contains(id) && seen_groups.insert(id.clone()) {
                        group_nodes.push(node.clone());
                    }
                }
                SidebarNode::Workspace { id } => {
                    // A workspace already inside a group is not a sibling of it.
                    if workspace_ids.contains(id)
                        && !placed.contains(id)
                        && seen_workspaces.insert(id.clone())
                    {
                        workspace_nodes.push(node.clone());
                    }
                }
            }
        }
        let group_order: Vec<String> = self.groups.iter().map(|g| g.id.clone()).collect();
        for id in group_order {
            if seen_groups.insert(id.clone()) {
                group_nodes.push(SidebarNode::Group { id });
            }
        }
        let workspace_order: Vec<String> = self.workspaces.iter().map(|w| w.id.clone()).collect();
        for id in workspace_order {
            if !placed.contains(&id) && seen_workspaces.insert(id.clone()) {
                workspace_nodes.push(SidebarNode::Workspace { id });
            }
        }
        workspace_nodes.extend(group_nodes);
        self.sidebar_order = workspace_nodes;
    }

    /// Keep `workspaces` in sidebar paint order (groups expanded in place) so
    /// every existing consumer of `workspaces()` — summaries, the collapsed
    /// rail, keyboard order — follows the grouped list without knowing about
    /// groups.
    fn sync_workspace_order(&mut self) {
        let mut ids: Vec<String> = Vec::with_capacity(self.workspaces.len());
        for node in &self.sidebar_order {
            match node {
                SidebarNode::Workspace { id } => ids.push(id.clone()),
                SidebarNode::Group { id } => {
                    if let Some(group) = self.group(id) {
                        ids.extend(group.members.iter().cloned());
                    }
                }
            }
        }
        let mut ordered = Vec::with_capacity(self.workspaces.len());
        for id in &ids {
            if let Some(index) = self.workspaces.iter().position(|w| &w.id == id) {
                ordered.push(self.workspaces.remove(index));
            }
        }
        ordered.append(&mut self.workspaces);
        self.workspaces = ordered;
    }

    pub fn validate_active(&mut self) {
        if self.active().is_none() {
            self.active_workspace = self
                .workspaces
                .first()
                .map(|workspace| workspace.id.clone());
        }
    }

    /// Load a persisted set without adding a fallback workspace. This is what
    /// a remote window uses: its list starts empty and is filled with the
    /// directory the SSH shell reported. Returns `None` when the file is
    /// missing or unreadable.
    pub fn load(path: &Path) -> Option<Self> {
        Self::load_with_error_handler(path, log_broken)
    }

    /// A migration source belongs to the old version. Even a malformed or
    /// unsupported source must remain byte-for-byte intact at its old path.
    pub fn load_readonly(path: &Path) -> Option<Self> {
        Self::load_with_error_handler(path, |_, _| {})
    }

    fn load_with_error_handler(path: &Path, on_error: fn(&Path, &str)) -> Option<Self> {
        let text = fs::read_to_string(path).ok()?;
        match serde_json::from_str::<PersistedState>(&text) {
            Ok(mut state) => {
                // A file from a newer build may use fields this binary does
                // not understand. Loading it would silently drop them and the
                // next save would overwrite the user's state; preserve the
                // file and start fresh instead.
                if state.version > STATE_VERSION {
                    on_error(
                        path,
                        &format!(
                            "state version {} is newer than this build's {STATE_VERSION}",
                            state.version
                        ),
                    );
                    return None;
                }
                // Duplicate ids make two rows address the same workspace, and
                // an empty id/root cannot be selected at all. Drop them before
                // anything indexes the list by id.
                let mut seen = std::collections::HashSet::new();
                state.workspaces.retain(|workspace| {
                    !workspace.id.is_empty()
                        && !workspace.root.as_os_str().is_empty()
                        && seen.insert(workspace.id.clone())
                });
                let max_id = state
                    .workspaces
                    .iter()
                    .filter_map(|workspace| workspace.id.strip_prefix('w'))
                    .chain(
                        state
                            .groups
                            .iter()
                            .filter_map(|group| group.id.strip_prefix('g')),
                    )
                    .filter_map(|suffix| suffix.parse::<u64>().ok())
                    .max()
                    .unwrap_or(0);
                state.next_id = state.next_id.max(max_id + 1);
                let mut set = Self {
                    workspaces: state.workspaces,
                    active_workspace: state.active_workspace,
                    next_id: state.next_id,
                    sidebar_order: state.sidebar_order,
                    groups: state.groups,
                };
                for workspace in &mut set.workspaces {
                    // Only local roots use OS path semantics. A remote root is
                    // a POSIX string and must stay byte-for-byte as saved.
                    if !workspace.remote {
                        workspace.root = simplify_path(workspace.root.clone());
                    }
                }
                set.normalize_sidebar();
                set.sync_workspace_order();
                set.validate_active();
                Some(set)
            }
            Err(error) => {
                on_error(path, &error.to_string());
                None
            }
        }
    }

    /// Load a remote window's state. Remote roots are POSIX paths on the SSH
    /// host, so an absolute path without `..` components is the only shape
    /// that can be resolved inside the server-side workspace. A corrupt file
    /// must not put SFTP outside that subtree.
    pub fn load_remote(path: &Path) -> Option<Self> {
        let mut set = Self::load(path)?;
        // Remote state files written by older builds have no `remote` flag;
        // this whole set belongs to an SSH window, so mark every root remote.
        for workspace in &mut set.workspaces {
            workspace.remote = true;
        }
        set.workspaces
            .retain(|workspace| is_remote_root(&workspace.root));
        set.normalize_sidebar();
        set.sync_workspace_order();
        set.validate_active();
        Some(set)
    }

    /// Load state, migrate/validate it, and fall back to a workspace at
    /// `fallback_root` when the file is missing or unreadable.
    ///
    /// A readable file with **no workspaces** keeps its groups: the fallback
    /// is added to that set instead of replacing it. The fallback is written
    /// back immediately, because the window's baseline is a clone of the
    /// returned set — a later merge would see the fallback as unchanged and
    /// never write it to a file whose workspace list is empty. Without this,
    /// every launch dropped the file's groups and re-added a fallback that was
    /// never saved.
    pub fn load_or_default(path: &Path, fallback_root: PathBuf) -> Self {
        match Self::load(path) {
            Some(set) if !set.is_empty() => set,
            Some(mut set) => {
                let baseline = set.clone();
                if set.add_local(fallback_root).is_err() {
                    set.active_workspace = None;
                }
                let _ = set.save_merging(path, &baseline);
                set
            }
            None => {
                let mut set = Self::default();
                if set.add_local(fallback_root).is_err() {
                    set.active_workspace = None;
                }
                set
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), WorkspaceError> {
        let state = PersistedState {
            version: STATE_VERSION,
            workspaces: self.workspaces.clone(),
            active_workspace: self.active_workspace.clone(),
            next_id: self.next_id,
            sidebar_order: self.sidebar_order.clone(),
            groups: self.groups.clone(),
        };
        let text = serde_json::to_string_pretty(&state)
            .map_err(|error| WorkspaceError::Io(error.to_string()))?;
        cob_persist::write_atomic(path, text.as_bytes())
            .map_err(|error| WorkspaceError::Io(error.to_string()))
    }

    /// Save this window's changes over a fresh read of `path`.
    ///
    /// `baseline` is the state this window last loaded or wrote. Only entries
    /// added, removed or changed since then are applied, so a second window's
    /// concurrent edits survive instead of being erased by a whole-file write.
    pub fn save_merging(&self, path: &Path, baseline: &Self) -> Result<(), WorkspaceError> {
        let disk = Self::load(path).unwrap_or_else(|| baseline.clone());
        self.merge_onto(disk, baseline).save(path)
    }

    /// Apply the changes between `baseline` and `self` onto `disk`.
    fn merge_onto(&self, mut disk: Self, baseline: &Self) -> Self {
        for previous in &baseline.workspaces {
            match self.workspaces.iter().find(|w| w.id == previous.id) {
                None => disk.workspaces.retain(|w| w.id != previous.id),
                Some(current) if current != previous => {
                    match disk.workspaces.iter_mut().find(|w| w.id == previous.id) {
                        Some(slot) => *slot = current.clone(),
                        None => disk.workspaces.push(current.clone()),
                    }
                }
                Some(_) => {}
            }
        }
        for current in &self.workspaces {
            let known = baseline.workspaces.iter().any(|w| w.id == current.id);
            let present = disk.workspaces.iter().any(|w| w.id == current.id);
            if !known && !present {
                disk.workspaces.push(current.clone());
            }
        }

        // Groups: add, remove and update this window's groups. A member that
        // another window added since our baseline (it is on disk but was not
        // in our baseline) is kept even when we edited the same group.
        for previous in &baseline.groups {
            match self.groups.iter().find(|group| group.id == previous.id) {
                None => disk.groups.retain(|group| group.id != previous.id),
                Some(current) if current != previous => {
                    match disk.groups.iter_mut().find(|group| group.id == previous.id) {
                        Some(slot) => {
                            let mut members = current.members.clone();
                            for member in &slot.members {
                                let known = previous.members.iter().any(|id| id == member)
                                    || members.contains(member);
                                if !known {
                                    members.push(member.clone());
                                }
                            }
                            slot.name = current.name.clone();
                            slot.collapsed = current.collapsed;
                            slot.members = members;
                        }
                        None => disk.groups.push(current.clone()),
                    }
                }
                Some(_) => {}
            }
        }
        for current in &self.groups {
            let known = baseline.groups.iter().any(|group| group.id == current.id);
            let present = disk.groups.iter().any(|group| group.id == current.id);
            if !known && !present {
                disk.groups.push(current.clone());
            }
        }

        if self.active_workspace != baseline.active_workspace {
            disk.active_workspace = self.active_workspace.clone();
        }
        if shared_sidebar_signature(self, baseline) != shared_sidebar_signature(baseline, self) {
            // Apply this window's order to the rows both sides know, while
            // keeping rows another window added since our baseline.
            let mut wanted: Vec<SidebarNode> = Vec::with_capacity(disk.sidebar_order.len());
            for node in &self.sidebar_order {
                let exists = match node {
                    SidebarNode::Workspace { id } => {
                        disk.workspaces.iter().any(|workspace| &workspace.id == id)
                    }
                    SidebarNode::Group { id } => disk.groups.iter().any(|group| &group.id == id),
                };
                if exists {
                    wanted.push(node.clone());
                }
            }
            for node in &disk.sidebar_order {
                let known = wanted.iter().any(|candidate| candidate == node);
                if !known {
                    wanted.push(node.clone());
                }
            }
            disk.sidebar_order = wanted;
        }
        disk.next_id = disk.next_id.max(self.next_id);
        disk.normalize_sidebar();
        disk.sync_workspace_order();
        disk.validate_active();
        disk
    }
}

/// The part of a window's sidebar tree that another window also knows about:
/// ordered top-level rows, plus each shared group's name, collapse state and
/// members. Equal signatures mean this window did not change anything the
/// other window can see, so a merge must not rewrite the order.
fn shared_sidebar_signature(set: &WorkspaceSet, other: &WorkspaceSet) -> Vec<String> {
    let other_workspaces: std::collections::HashSet<&str> =
        other.workspaces.iter().map(|w| w.id.as_str()).collect();
    let other_groups: std::collections::HashSet<&str> =
        other.groups.iter().map(|g| g.id.as_str()).collect();
    let mut out = Vec::new();
    for node in &set.sidebar_order {
        match node {
            SidebarNode::Workspace { id } => {
                if other_workspaces.contains(id.as_str()) {
                    out.push(format!("w:{id}"));
                }
            }
            SidebarNode::Group { id } => {
                if !other_groups.contains(id.as_str()) {
                    continue;
                }
                out.push(format!("g:{id}"));
                if let Some(group) = set.group(id) {
                    out.push(format!("n:{}", group.name));
                    out.push(format!("c:{}", group.collapsed));
                    for member in &group.members {
                        if other_workspaces.contains(member.as_str()) {
                            out.push(format!("m:{member}"));
                        }
                    }
                }
            }
        }
    }
    out
}

#[derive(Serialize, Deserialize)]
struct PersistedState {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    workspaces: Vec<Workspace>,
    #[serde(default)]
    active_workspace: Option<String>,
    #[serde(default = "default_next_id")]
    next_id: u64,
    #[serde(default)]
    sidebar_order: Vec<SidebarNode>,
    #[serde(default)]
    groups: Vec<WorkspaceGroup>,
}

fn same_path(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    } else {
        left == right
    }
}

/// `fs::canonicalize` returns a `\\?\` verbatim path on Windows. It is valid
/// for syscalls but makes shells display a provider-qualified prompt, so store
/// the simplified form instead.
fn simplify_path(path: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return path;
    }
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path
}

/// Canonical spelling of a remote (POSIX) root: absolute, no empty or `.`
/// segments, no trailing slash except for `/` itself. `..` is rejected
/// because the caller must canonicalize over SFTP before adding it.
fn normalize_remote_root(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if !raw.starts_with('/') || raw.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => continue,
            ".." => return None,
            _ => parts.push(part),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn log_broken(path: &Path, error: &str) {
    let stamp = now_secs();
    let backup = path.with_file_name(format!("state.json.broken-{stamp}"));
    let _ = fs::rename(path, &backup);
    log::warn!(
        "workspace state was invalid ({error}); moved to {}",
        backup.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let unique = format!(
            "cob-workspace-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn add_activate_and_remove() {
        let first = temp_dir("one");
        let second = temp_dir("two");
        let mut set = WorkspaceSet::new_default(first.clone()).unwrap();
        let first_id = set.active_id().unwrap().to_string();
        assert_eq!(
            set.active().unwrap().local_root(),
            Some(simplify_path(fs::canonicalize(&first).unwrap()).as_path())
        );

        let added = set.add_local(second.clone()).unwrap();
        assert_eq!(set.active_id(), Some(added.id.as_str()));
        assert_eq!(set.len(), 2);

        let duplicate = set.add_local(second.clone()).unwrap();
        assert_eq!(duplicate.id, added.id);
        assert_eq!(set.len(), 2);

        assert!(set.activate(&first_id));
        assert_eq!(set.active_id(), Some(first_id.as_str()));
        let removed = set.remove(&added.id).unwrap();
        assert_eq!(removed.id, added.id);
        assert_eq!(set.len(), 1);
        assert!(set.active_id().is_some());
        let _ = fs::remove_dir_all(first);
        let _ = fs::remove_dir_all(second);
    }

    #[test]
    fn workspaces_move_before_or_after_without_changing_active() {
        let mut set = WorkspaceSet::default();
        let first = set.add_remote("/srv/a").unwrap().id;
        let second = set.add_remote("/srv/b").unwrap().id;
        let third = set.add_remote("/srv/c").unwrap().id;
        assert!(set.activate(&second));

        assert!(set.move_workspace(&first, &third, false));
        assert_eq!(
            set.workspaces()
                .iter()
                .map(|workspace| workspace.id.as_str())
                .collect::<Vec<_>>(),
            [second.as_str(), first.as_str(), third.as_str()]
        );
        assert_eq!(set.active_id(), Some(second.as_str()));

        assert!(set.move_workspace(&third, &second, true));
        assert_eq!(
            set.workspaces()
                .iter()
                .map(|workspace| workspace.id.as_str())
                .collect::<Vec<_>>(),
            [second.as_str(), third.as_str(), first.as_str()]
        );
        assert!(!set.move_workspace(&second, &third, false));
        assert!(!set.move_workspace("missing", &first, false));
        assert_eq!(set.active_id(), Some(second.as_str()));
    }

    #[test]
    fn find_local_matches_canonically_but_does_not_activate() {
        let first = temp_dir("find-local-one");
        let second = temp_dir("find-local-two");
        let mut set = WorkspaceSet::new_default(first.clone()).unwrap();
        let first_id = set.active_id().unwrap().to_string();
        let second_id = set.add_local(second.clone()).unwrap().id;
        assert!(set.activate(&first_id));

        assert_eq!(
            set.find_local(&second)
                .map(|workspace| workspace.id.as_str()),
            Some(second_id.as_str())
        );
        // A dotted spelling canonicalizes to the same folder.
        assert_eq!(
            set.find_local(&second.join("."))
                .map(|workspace| workspace.id.as_str()),
            Some(second_id.as_str())
        );
        assert_eq!(
            set.active_id(),
            Some(first_id.as_str()),
            "a lookup must not switch the active workspace"
        );

        let missing = temp_dir("find-local-missing");
        assert!(set.find_local(&missing).is_none());
        let _ = fs::remove_dir_all(first);
        let _ = fs::remove_dir_all(second);
        let _ = fs::remove_dir_all(missing);
    }

    #[test]
    fn find_remote_normalizes_the_query_without_activating() {
        let mut set = WorkspaceSet::default();
        let first = set.add_remote("/srv/app").unwrap();
        let second = set.add_remote("/srv/other").unwrap();
        assert!(set.activate(&first.id));

        assert_eq!(
            set.find_remote("/srv//other/")
                .map(|workspace| workspace.id.as_str()),
            Some(second.id.as_str())
        );
        assert_eq!(
            set.find_remote("/srv/other")
                .map(|workspace| workspace.id.as_str()),
            Some(second.id.as_str())
        );
        assert!(set.find_remote("/srv/missing").is_none());
        assert_eq!(
            set.active_id(),
            Some(first.id.as_str()),
            "a lookup must not switch the active workspace"
        );
    }

    #[test]
    fn save_and_load_roundtrip() {
        let root = temp_dir("state-root");
        let state_dir = temp_dir("state-dir");
        let path = state_dir.join("state.json");
        let mut set = WorkspaceSet::new_default(root.clone()).unwrap();
        let active = set.active_id().unwrap().to_string();
        set.rename(&active, "My Workspace");
        set.save(&path).unwrap();

        let loaded = WorkspaceSet::load_or_default(&path, temp_dir("fallback"));
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.active().unwrap().name, "My Workspace");
        assert_eq!(
            loaded.active().unwrap().local_root(),
            Some(simplify_path(fs::canonicalize(&root).unwrap()).as_path())
        );
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn terminals_are_hidden_by_default_and_persist_per_workspace() {
        let root = temp_dir("terminals-root");
        let state_dir = temp_dir("terminals-dir");
        let path = state_dir.join("state.json");
        let mut set = WorkspaceSet::new_default(root.clone()).unwrap();
        let id = set.active_id().unwrap().to_string();
        assert!(
            !set.active().unwrap().show_terminals,
            "the sidebar must start as an agent monitor"
        );

        assert!(set.set_show_terminals(&id, true));
        set.save(&path).unwrap();
        let mut loaded = WorkspaceSet::load_or_default(&path, temp_dir("fallback"));
        assert!(loaded.get(&id).unwrap().show_terminals);
        assert!(!loaded.set_show_terminals("missing", true));

        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn workspace_tags_persist_and_can_be_cleared() {
        let state_dir = temp_dir("workspace-tag");
        let path = state_dir.join("state.json");
        let mut set = WorkspaceSet::default();
        let first = set.add_remote("/srv/app").unwrap();
        let second = set.add_remote("/srv/other/app").unwrap();

        assert!(set.set_tag(&first.id, Some("  api  ".to_string())));
        assert!(set.set_tag(&second.id, Some("web".to_string())));
        assert_eq!(set.get(&first.id).unwrap().tag(), Some("api"));
        assert_eq!(set.get(&second.id).unwrap().tag(), Some("web"));
        set.save(&path).unwrap();

        let mut loaded = WorkspaceSet::load(&path).unwrap();
        assert_eq!(loaded.get(&first.id).unwrap().tag(), Some("api"));
        assert_eq!(loaded.get(&second.id).unwrap().tag(), Some("web"));

        assert!(loaded.set_tag(&first.id, Some("   ".to_string())));
        assert_eq!(loaded.get(&first.id).unwrap().tag(), None);
        assert!(!loaded.set_tag("missing", Some("x".to_string())));

        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn session_order_roundtrips_and_drops_duplicate_ids() {
        let state_dir = temp_dir("session-order");
        let path = state_dir.join("state.json");
        let mut set = WorkspaceSet::default();
        let workspace = set.add_remote("/srv/app").unwrap();
        assert!(set.set_session_order(
            &workspace.id,
            ["p3", "p1", "p3", "", "p2"].into_iter().map(str::to_string),
        ));
        set.save(&path).unwrap();

        let loaded = WorkspaceSet::load(&path).unwrap();
        assert_eq!(
            loaded.get(&workspace.id).unwrap().session_order(),
            ["p3", "p1", "p2"]
        );
        assert!(!loaded.get(&workspace.id).unwrap().show_terminals);
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn save_merging_persists_order_without_dropping_another_windows_workspace() {
        let state_dir = temp_dir("merge-order");
        let path = state_dir.join("state.json");
        let mut window_a = WorkspaceSet::default();
        let a = window_a.add_remote("/srv/a").unwrap().id;
        let b = window_a.add_remote("/srv/b").unwrap().id;
        window_a.save(&path).unwrap();

        let mut window_b = WorkspaceSet::load(&path).unwrap();
        let baseline_b = window_b.clone();
        let baseline_a = window_a.clone();

        let c = window_a.add_remote("/srv/c").unwrap().id;
        window_a.save_merging(&path, &baseline_a).unwrap();
        assert!(window_b.move_workspace(&b, &a, false));
        window_b.save_merging(&path, &baseline_b).unwrap();

        let merged = WorkspaceSet::load(&path).unwrap();
        assert_eq!(
            merged
                .workspaces()
                .iter()
                .map(|workspace| workspace.id.as_str())
                .collect::<Vec<_>>(),
            [b.as_str(), a.as_str(), c.as_str()]
        );
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn state_without_show_terminals_keeps_terminals_hidden() {
        let state_dir = temp_dir("legacy-terminals");
        let path = state_dir.join("state.json");
        fs::create_dir_all(&state_dir).unwrap();
        fs::write(
            &path,
            r#"{"version":1,"workspaces":[{"id":"w1","name":"old","root":"C:\\old","created_at":1}],"active_workspace":"w1","next_id":2}"#,
        )
        .unwrap();

        let loaded = WorkspaceSet::load_or_default(&path, temp_dir("fallback"));
        assert_eq!(loaded.len(), 1);
        assert!(!loaded.get("w1").unwrap().show_terminals);

        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn a_newer_state_version_is_preserved_instead_of_downgraded() {
        let state_dir = temp_dir("newer-version");
        let path = state_dir.join("state.json");
        fs::write(
            &path,
            r#"{"version":99,"workspaces":[{"id":"w1","name":"future","root":"C:\\future","created_at":1}],"next_id":2}"#,
        )
        .unwrap();
        assert!(WorkspaceSet::load(&path).is_none());
        assert!(!path.exists(), "the newer state must not be overwritten");
        let preserved = fs::read_dir(&state_dir).unwrap().any(|entry| {
            entry
                .ok()
                .and_then(|entry| entry.file_name().into_string().ok())
                .is_some_and(|name| name.starts_with("state.json.broken-"))
        });
        assert!(preserved, "the newer state should be kept as a backup");
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn duplicate_or_empty_workspace_ids_are_dropped_on_load() {
        let state_dir = temp_dir("duplicate-ids");
        let path = state_dir.join("state.json");
        fs::write(
            &path,
            r#"{"version":1,"workspaces":[
                {"id":"w1","name":"first","root":"C:\\one","created_at":1},
                {"id":"w1","name":"second","root":"C:\\two","created_at":2},
                {"id":"","name":"empty","root":"C:\\three","created_at":3}
            ],"active_workspace":"w1","next_id":2}"#,
        )
        .unwrap();
        let loaded = WorkspaceSet::load(&path).expect("state should load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.get("w1").unwrap().name, "first");
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn a_remote_state_file_cannot_smuggle_a_relative_root() {
        let state_dir = temp_dir("remote-roots");
        let path = state_dir.join("state.json");
        fs::write(
            &path,
            r#"{"version":1,"workspaces":[
                {"id":"w1","name":"ok","root":"/srv/app","created_at":1},
                {"id":"w2","name":"escape","root":"/srv/../etc","created_at":2},
                {"id":"w3","name":"relative","root":"srv/app","created_at":3}
            ],"active_workspace":"w2","next_id":4}"#,
        )
        .unwrap();
        let loaded = WorkspaceSet::load_remote(&path).expect("state should load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.get("w1").unwrap().name, "ok");
        assert_eq!(loaded.active_id(), Some("w1"));
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn remote_workspaces_need_no_local_directory_and_dedup_exactly() {
        let mut set = WorkspaceSet::default();
        let added = set.add_remote("/srv/app/").unwrap();
        assert_eq!(set.active_id(), Some(added.id.as_str()));
        assert_eq!(added.name, "app");
        assert_eq!(added.remote_root(), Some("/srv/app"));

        let duplicate = set.add_remote("/srv//app").unwrap();
        assert_eq!(duplicate.id, added.id);
        assert_eq!(set.len(), 1);

        // Remote paths are case-sensitive even when CobDeck runs on Windows.
        set.add_remote("/srv/App").unwrap();
        assert_eq!(set.len(), 2);

        assert!(matches!(
            set.add_remote("relative/path"),
            Err(WorkspaceError::InvalidRemoteRoot(_))
        ));
        assert!(matches!(
            set.add_remote("/srv/../etc"),
            Err(WorkspaceError::InvalidRemoteRoot(_))
        ));

        let root = set.add_remote("/").unwrap();
        assert_eq!(root.name, "/");
        assert_eq!(root.remote_root(), Some("/"));
    }

    #[test]
    fn a_remote_root_is_never_exposed_as_a_local_path() {
        let mut set = WorkspaceSet::default();
        set.add_remote("/srv/app").unwrap();
        assert!(set.active_local_root().is_none());
        assert_eq!(set.active_remote_root(), Some("/srv/app"));
        assert!(set.active().unwrap().is_remote());

        let root = temp_dir("local-accessor");
        let local = WorkspaceSet::new_default(root.clone()).unwrap();
        assert!(local.active_remote_root().is_none());
        assert!(local.active_local_root().is_some());
        assert!(!local.active().unwrap().is_remote());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn remote_state_roundtrips_without_a_local_fallback() {
        let state_dir = temp_dir("remote-state");
        let path = state_dir.join("state.json");
        assert!(WorkspaceSet::load(&path).is_none());

        let mut set = WorkspaceSet::default();
        set.add_remote("/home/dev/work").unwrap();
        let active = set.active_id().unwrap().to_string();
        set.rename(&active, "Remote work");
        set.save(&path).unwrap();

        let loaded = WorkspaceSet::load(&path).expect("remote state");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.active().unwrap().name, "Remote work");
        assert_eq!(loaded.active_id(), Some(active.as_str()));
        assert_eq!(
            loaded.active().unwrap().remote_root(),
            Some("/home/dev/work")
        );

        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn empty_or_corrupt_state_falls_back() {
        let root = temp_dir("fallback-root");
        let state_dir = temp_dir("corrupt-dir");
        let path = state_dir.join("state.json");
        fs::write(&path, "{not json").unwrap();
        let loaded = WorkspaceSet::load_or_default(&path, root.clone());
        assert_eq!(loaded.len(), 1);
        assert!(loaded.active().is_some());
        assert!(
            state_dir
                .read_dir()
                .unwrap()
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().contains("broken"))
        );
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn save_merging_keeps_the_other_windows_edits() {
        let state_dir = temp_dir("merge");
        let path = state_dir.join("state.json");

        let mut window_a = WorkspaceSet::default();
        let a = window_a.add_remote("/srv/a").unwrap().id;
        let b = window_a.add_remote("/srv/b").unwrap().id;
        window_a.save(&path).unwrap();

        // Both windows start from the same file.
        let mut window_b = WorkspaceSet::load(&path).unwrap();
        let baseline_b = window_b.clone();
        let baseline_a = window_a.clone();

        // A adds a workspace and renames one; B only renames its own.
        let c = window_a.add_remote("/srv/c").unwrap().id;
        window_a.rename(&a, "renamed-a");
        window_a.save_merging(&path, &baseline_a).unwrap();
        window_b.rename(&b, "renamed-b");
        window_b.save_merging(&path, &baseline_b).unwrap();

        let merged = WorkspaceSet::load(&path).unwrap();
        assert_eq!(merged.get(&a).unwrap().name, "renamed-a");
        assert_eq!(merged.get(&b).unwrap().name, "renamed-b");
        assert_eq!(merged.get(&c).unwrap().remote_root(), Some("/srv/c"));

        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn save_merging_removes_only_what_this_window_removed() {
        let state_dir = temp_dir("merge-remove");
        let path = state_dir.join("state.json");

        let mut window_a = WorkspaceSet::default();
        let a = window_a.add_remote("/srv/a").unwrap().id;
        let b = window_a.add_remote("/srv/b").unwrap().id;
        window_a.save(&path).unwrap();

        let mut window_b = WorkspaceSet::load(&path).unwrap();
        let baseline_b = window_b.clone();
        let baseline_a = window_a.clone();

        let c = window_a.add_remote("/srv/c").unwrap().id;
        window_a.save_merging(&path, &baseline_a).unwrap();
        window_b.remove(&b);
        window_b.save_merging(&path, &baseline_b).unwrap();

        let merged = WorkspaceSet::load(&path).unwrap();
        assert!(merged.get(&a).is_some());
        assert!(merged.get(&b).is_none());
        assert!(merged.get(&c).is_some());

        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn ungrouped_workspaces_sort_above_every_group() {
        let mut set = WorkspaceSet::default();
        let a = set.add_remote("/srv/a").unwrap().id;
        let b = set.add_remote("/srv/b").unwrap().id;
        let c = set.add_remote("/srv/c").unwrap().id;
        let group = set.create_group("Work");
        assert!(set.move_workspace_into_group(&b, &group.id));
        assert_eq!(
            sidebar_ids(&set),
            [a.as_str(), c.as_str(), group.id.as_str()]
        );

        // An old or hand-edited file with a group above the workspaces loads
        // into the canonical order: ungrouped rows first, then the groups.
        let state_dir = temp_dir("groups-above");
        let path = state_dir.join("state.json");
        let state = serde_json::json!({
            "version": 2,
            "workspaces": [
                {"id": a, "name": "a", "root": "/srv/a", "created_at": 1},
                {"id": b, "name": "b", "root": "/srv/b", "created_at": 2},
                {"id": c, "name": "c", "root": "/srv/c", "created_at": 3},
            ],
            "active_workspace": a,
            "next_id": 10,
            "sidebar_order": [
                {"kind": "group", "id": group.id},
                {"kind": "workspace", "id": c},
                {"kind": "workspace", "id": a},
            ],
            "groups": [{"id": group.id, "name": "Work", "members": [b]}],
        });
        fs::write(&path, serde_json::to_string(&state).unwrap()).unwrap();
        let loaded = WorkspaceSet::load(&path).unwrap();
        assert_eq!(
            sidebar_ids(&loaded),
            [c.as_str(), a.as_str(), group.id.as_str()]
        );
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn groups_reorder_among_themselves_beneath_the_workspaces() {
        let mut set = WorkspaceSet::default();
        let workspace = set.add_remote("/srv/w").unwrap().id;
        let first = set.create_group("G1").id;
        let second = set.create_group("G2").id;
        let third = set.create_group("G3").id;
        assert_eq!(
            sidebar_ids(&set),
            [
                workspace.as_str(),
                first.as_str(),
                second.as_str(),
                third.as_str()
            ]
        );

        assert!(set.move_group(&third, &first, false));
        assert_eq!(
            sidebar_ids(&set),
            [
                workspace.as_str(),
                third.as_str(),
                first.as_str(),
                second.as_str()
            ]
        );
        assert!(set.move_group(&third, &second, true));
        assert_eq!(
            sidebar_ids(&set),
            [
                workspace.as_str(),
                first.as_str(),
                second.as_str(),
                third.as_str()
            ]
        );
        // A group never leaves the block below the ungrouped workspaces.
        assert!(!set.move_group(&first, &second, false));
        assert!(!set.move_group("missing", &second, false));
    }

    #[test]
    fn moving_a_workspace_out_of_a_group_joins_the_ungrouped_block() {
        let mut set = WorkspaceSet::default();
        let a = set.add_remote("/srv/a").unwrap().id;
        let b = set.add_remote("/srv/b").unwrap().id;
        let c = set.add_remote("/srv/c").unwrap().id;
        let group = set.create_group("Work");
        assert!(set.move_workspace_into_group(&b, &group.id));
        assert_eq!(
            sidebar_ids(&set),
            [a.as_str(), c.as_str(), group.id.as_str()]
        );

        assert!(set.move_workspace_to_top_level(&b));
        assert_eq!(
            sidebar_ids(&set),
            [a.as_str(), c.as_str(), b.as_str(), group.id.as_str()],
            "the workspace lands at the end of the ungrouped block, above the group"
        );
        assert!(
            !set.move_workspace_to_top_level(&b),
            "already the last ungrouped workspace"
        );
    }

    fn sidebar_ids(set: &WorkspaceSet) -> Vec<&str> {
        set.sidebar_nodes().iter().map(SidebarNode::id).collect()
    }

    #[test]
    fn groups_keep_member_order_and_collapse_through_a_reload() {
        let state_dir = temp_dir("group-roundtrip");
        let path = state_dir.join("state.json");
        let mut set = WorkspaceSet::default();
        let a = set.add_remote("/srv/a").unwrap().id;
        let b = set.add_remote("/srv/b").unwrap().id;
        let c = set.add_remote("/srv/c").unwrap().id;

        let group = set.create_group("Frontend");
        assert!(set.move_workspace_into_group(&a, &group.id));
        assert!(set.move_workspace_into_group(&c, &group.id));
        // Reordering inside the group uses the same move as a top-level row.
        assert!(set.move_workspace(&c, &a, false));
        assert!(set.set_group_collapsed(&group.id, true));
        assert_eq!(set.group_of(&c), Some(group.id.as_str()));
        set.save(&path).unwrap();

        let loaded = WorkspaceSet::load(&path).unwrap();
        assert_eq!(
            loaded
                .sidebar_nodes()
                .iter()
                .map(SidebarNode::id)
                .collect::<Vec<_>>(),
            [b.as_str(), group.id.as_str()]
        );
        let stored = loaded.group(&group.id).unwrap();
        assert_eq!(stored.name, "Frontend");
        assert!(stored.collapsed);
        assert_eq!(stored.members(), [c.as_str(), a.as_str()]);
        assert_eq!(
            loaded
                .workspaces()
                .iter()
                .map(|workspace| workspace.id.as_str())
                .collect::<Vec<_>>(),
            [b.as_str(), c.as_str(), a.as_str()],
            "the flat list follows the grouped paint order"
        );

        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn dissolving_a_group_returns_its_members_at_its_position() {
        let mut set = WorkspaceSet::default();
        let a = set.add_remote("/srv/a").unwrap().id;
        let b = set.add_remote("/srv/b").unwrap().id;
        let c = set.add_remote("/srv/c").unwrap().id;
        let group = set.create_group("Work");
        assert!(set.move_workspace_into_group(&a, &group.id));
        assert!(set.move_workspace_into_group(&b, &group.id));

        assert!(set.dissolve_group(&group.id));
        assert!(set.groups().is_empty());
        assert_eq!(
            set.sidebar_nodes()
                .iter()
                .map(SidebarNode::id)
                .collect::<Vec<_>>(),
            [c.as_str(), a.as_str(), b.as_str()]
        );
        assert_eq!(set.len(), 3, "no workspace is removed with the group");

        // An empty group dissolves too, and a missing id is a no-op.
        let empty = set.create_group("Empty");
        assert!(set.dissolve_group(&empty.id));
        assert!(!set.dissolve_group(&empty.id));
    }

    #[test]
    fn a_workspace_moves_between_a_group_and_the_top_level() {
        let mut set = WorkspaceSet::default();
        let a = set.add_remote("/srv/a").unwrap().id;
        let b = set.add_remote("/srv/b").unwrap().id;
        let group = set.create_group("Work");
        assert!(set.move_workspace_into_group(&a, &group.id));
        assert_eq!(set.group(&group.id).unwrap().members(), [a.as_str()]);

        // Dropping onto a top-level row leaves the group.
        assert!(set.move_workspace(&a, &b, true));
        assert_eq!(set.group_of(&a), None);
        assert!(set.group(&group.id).unwrap().members().is_empty());
        assert_eq!(
            set.sidebar_nodes()
                .iter()
                .map(SidebarNode::id)
                .collect::<Vec<_>>(),
            [b.as_str(), a.as_str(), group.id.as_str()]
        );

        // Dropping onto a group row appends to it.
        assert!(set.move_workspace_into_group(&a, &group.id));
        assert_eq!(set.group(&group.id).unwrap().members(), [a.as_str()]);
        assert_eq!(
            set.sidebar_nodes()
                .iter()
                .map(SidebarNode::id)
                .collect::<Vec<_>>(),
            [b.as_str(), group.id.as_str()]
        );
    }

    /// The group schema bumped the file version. A file written by this build
    /// must declare it, so an older binary refuses (and backs up) the file
    /// instead of loading it without groups and overwriting them.
    /// A file whose workspace list is empty but whose groups are not must not
    /// lose the groups on startup, and the fallback workspace it gains must
    /// reach the file; otherwise every launch repeats the fallback and the
    /// groups written in between are dropped at the next start.
    #[test]
    fn a_file_with_groups_but_no_workspaces_keeps_its_groups_and_saves_the_fallback() {
        let state_dir = temp_dir("groups-no-workspaces");
        let path = state_dir.join("state.json");
        let root = temp_dir("groups-no-workspaces-root");
        fs::write(
            &path,
            r#"{"version":2,"workspaces":[],"active_workspace":null,"next_id":6,
                "sidebar_order":[{"kind":"group","id":"g5"}],
                "groups":[{"id":"g5","name":"Group 1","members":[]}]}"#,
        )
        .unwrap();

        let set = WorkspaceSet::load_or_default(&path, root.clone());
        assert_eq!(set.len(), 1, "the fallback workspace is added");
        assert_eq!(set.groups().len(), 1, "the group survives the fallback");
        assert_eq!(set.groups()[0].name, "Group 1");
        assert_eq!(
            set.active_id(),
            set.workspaces().first().map(|w| w.id.as_str())
        );

        let reloaded = WorkspaceSet::load(&path).expect("the merged file loads");
        assert_eq!(
            reloaded.len(),
            1,
            "the fallback workspace is written, not only held in memory"
        );
        assert_eq!(reloaded.groups().len(), 1);
        assert_eq!(
            reloaded.sidebar_nodes().len(),
            2,
            "the fallback is a top-level row next to the group"
        );

        let _ = fs::remove_dir_all(state_dir);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_saved_file_declares_the_current_state_version() {
        let state_dir = temp_dir("version");
        let path = state_dir.join("state.json");
        let mut set = WorkspaceSet::default();
        set.add_remote("/srv/a").unwrap();
        set.create_group("Group 1");
        set.save(&path).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["version"], STATE_VERSION);
        assert_eq!(value["groups"].as_array().unwrap().len(), 1);
        assert_eq!(value["sidebar_order"].as_array().unwrap().len(), 2);

        // A version-1 file (no groups) still loads.
        fs::write(
            &path,
            r#"{"version":1,"workspaces":[
                {"id":"w1","name":"one","root":"C:\\one","created_at":1}
            ],"active_workspace":"w1","next_id":2}"#,
        )
        .unwrap();
        let legacy = WorkspaceSet::load(&path).expect("a v1 file loads");
        assert_eq!(legacy.len(), 1);
        assert!(legacy.groups().is_empty());

        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn a_legacy_state_file_lists_every_workspace_at_the_top_level() {
        let state_dir = temp_dir("legacy-groups");
        let path = state_dir.join("state.json");
        fs::write(
            &path,
            r#"{"version":1,"workspaces":[
                {"id":"w1","name":"one","root":"C:\\one","created_at":1},
                {"id":"w2","name":"two","root":"C:\\two","created_at":2}
            ],"active_workspace":"w1","next_id":3}"#,
        )
        .unwrap();
        let loaded = WorkspaceSet::load(&path).unwrap();
        assert!(loaded.groups().is_empty());
        assert_eq!(
            loaded
                .sidebar_nodes()
                .iter()
                .map(SidebarNode::id)
                .collect::<Vec<_>>(),
            ["w1", "w2"]
        );
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn save_merging_keeps_another_windows_group_and_membership() {
        let state_dir = temp_dir("merge-groups");
        let path = state_dir.join("state.json");
        let mut window_a = WorkspaceSet::default();
        let a = window_a.add_remote("/srv/a").unwrap().id;
        window_a.save(&path).unwrap();

        let mut window_b = WorkspaceSet::load(&path).unwrap();
        let baseline_a = window_a.clone();
        let baseline_b = window_b.clone();

        // A groups its workspace; B independently adds a workspace.
        let group = window_a.create_group("Group 1");
        assert!(window_a.move_workspace_into_group(&a, &group.id));
        window_a.save_merging(&path, &baseline_a).unwrap();
        let b = window_b.add_remote("/srv/b").unwrap().id;
        window_b.save_merging(&path, &baseline_b).unwrap();

        let merged = WorkspaceSet::load(&path).unwrap();
        assert_eq!(merged.get(&a).unwrap().remote_root(), Some("/srv/a"));
        assert_eq!(merged.get(&b).unwrap().remote_root(), Some("/srv/b"));
        let merged_group = merged
            .group(&group.id)
            .expect("A's group survives B's write");
        assert_eq!(merged_group.name, "Group 1");
        assert_eq!(merged_group.members(), [a.as_str()]);
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn closed_state_and_last_opened_roundtrip_and_touch_keeps_closed() {
        let state_dir = temp_dir("closed-roundtrip");
        let path = state_dir.join("state.json");
        let mut set = WorkspaceSet::default();
        let first = set.add_remote("/srv/a").unwrap().id;
        let second = set.add_remote("/srv/b").unwrap().id;
        assert!(set.mark_opened(&first, 1_000));
        assert!(set.set_closed(&first, true));
        assert!(set.touch_opened(&first, 2_000));
        assert!(set.get(&first).unwrap().is_closed());
        assert_eq!(set.get(&first).unwrap().last_opened_at(), 2_000);
        assert!(set.mark_opened(&first, 3_000));
        assert!(!set.get(&first).unwrap().is_closed());
        assert_eq!(set.get(&first).unwrap().last_opened_at(), 3_000);
        assert!(set.set_closed(&second, true));
        set.save(&path).unwrap();

        let loaded = WorkspaceSet::load(&path).unwrap();
        assert!(!loaded.get(&first).unwrap().is_closed());
        assert_eq!(loaded.get(&first).unwrap().last_opened_at(), 3_000);
        assert!(loaded.get(&second).unwrap().is_closed());
        let _ = fs::remove_dir_all(state_dir);
    }

    #[test]
    fn removing_last_workspace_clears_active() {
        let root = temp_dir("last");
        let mut set = WorkspaceSet::new_default(root.clone()).unwrap();
        let id = set.active_id().unwrap().to_string();
        set.remove(&id);
        assert!(set.is_empty());
        assert!(set.active_id().is_none());
        let _ = fs::remove_dir_all(root);
    }
}
