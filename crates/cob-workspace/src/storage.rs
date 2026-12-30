//! Workspace file versions, migration reads, recovery and per-window merges.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{
    STATE_VERSION, SidebarNode, Workspace, WorkspaceError, WorkspaceGroup, WorkspaceSet,
    default_next_id, simplify_path,
};

/// A remote workspace root is an absolute POSIX path with no `..` segment.
fn is_remote_root(root: &Path) -> bool {
    let text = root.to_string_lossy();
    text.starts_with('/') && !text.split('/').any(|part| part == "..")
}

impl WorkspaceSet {
    /// Load a persisted set without adding a fallback workspace. This is what
    /// a remote window uses: its list starts empty and is filled with the
    /// directory the SSH shell reported. Returns `None` when the file is
    /// missing or unreadable.
    pub fn load(path: &Path) -> Option<Self> {
        Self::read_recovering(path).unwrap_or_else(|error| {
            log::warn!("cannot load or preserve {}: {error}", path.display());
            None
        })
    }

    /// A migration source belongs to the old version. Even a malformed or
    /// unsupported source must remain byte-for-byte intact at its old path.
    pub fn load_readonly(path: &Path) -> Option<Self> {
        Self::read(path).ok().flatten()
    }

    fn read_recovering(path: &Path) -> io::Result<Option<Self>> {
        match Self::read(path) {
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                let backup = cob_persist::move_aside(path)?;
                log::warn!(
                    "invalid workspace state ({error}), moved to {}",
                    backup.display()
                );
                Ok(None)
            }
            result => result,
        }
    }

    fn read(path: &Path) -> io::Result<Option<Self>> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut state = serde_json::from_slice::<PersistedState>(&bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "malformed workspace data"))?;
        if state.version > STATE_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "state version {} is newer than {STATE_VERSION}",
                    state.version
                ),
            ));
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
        Ok(Some(set))
    }

    /// Load a remote window's state. Remote roots are POSIX paths on the SSH
    /// host, so an absolute path without `..` components is the only shape
    /// that can be resolved inside the server-side workspace. A corrupt file
    /// must not put SFTP outside that subtree.
    pub fn load_remote(path: &Path) -> Option<Self> {
        Self::load(path).map(Self::into_remote)
    }

    /// Apply the remote-root checks to a legacy file without moving it on
    /// parse or version errors. A failed import must be retryable.
    pub fn load_remote_readonly(path: &Path) -> Option<Self> {
        Self::load_readonly(path).map(Self::into_remote)
    }

    fn into_remote(mut self) -> Self {
        // Remote state files written by older builds have no `remote` flag;
        // this whole set belongs to an SSH window, so mark every root remote.
        for workspace in &mut self.workspaces {
            workspace.remote = true;
        }
        self.workspaces
            .retain(|workspace| is_remote_root(&workspace.root));
        self.normalize_sidebar();
        self.sync_workspace_order();
        self.validate_active();
        self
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
        // Missing or successfully preserved state can fall back to the
        // baseline. A failed read or backup must not turn into a blind write.
        let disk = Self::read_recovering(path)
            .map_err(|error| {
                WorkspaceError::Io(format!(
                    "cannot read or preserve {}: {error}",
                    path.display()
                ))
            })?
            .unwrap_or_else(|| baseline.clone());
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
