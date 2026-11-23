//! Workspace list, root validation and small JSON state store.
//!
//! A workspace is a local directory for now. The type is deliberately separate
//! from GPUI so remote workspaces can be added without touching the shell.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const STATE_VERSION: u32 = 1;

/// A remote workspace root is an absolute POSIX path with no `..` segment.
fn is_remote_root(root: &Path) -> bool {
    let text = root.to_string_lossy();
    text.starts_with('/') && !text.split('/').any(|part| part == "..")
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
        let canonical = simplify_path(canonical);
        if let Some(existing) = self.workspaces.iter().find(|workspace| {
            workspace
                .local_root()
                .is_some_and(|root| same_path(root, &canonical))
        }) {
            let existing = existing.clone();
            self.active_workspace = Some(existing.id.clone());
            return Ok(existing);
        }

        let id = format!("w{}", self.next_id);
        self.next_id += 1;
        let workspace = Workspace::new_local(id.clone(), canonical);
        self.workspaces.push(workspace.clone());
        self.active_workspace = Some(id);
        Ok(workspace)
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
        Some(removed)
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

    /// Move one workspace immediately before or after another workspace in the
    /// same set. The active workspace is stored by id, so reordering never
    /// changes which folder is selected.
    pub fn move_workspace(
        &mut self,
        workspace_id: &str,
        target_workspace_id: &str,
        after_target: bool,
    ) -> bool {
        let Some(source_index) = self
            .workspaces
            .iter()
            .position(|workspace| workspace.id == workspace_id)
        else {
            return false;
        };
        let Some(target_index) = self
            .workspaces
            .iter()
            .position(|workspace| workspace.id == target_workspace_id)
        else {
            return false;
        };
        if source_index == target_index {
            return false;
        }

        let mut insertion_index = target_index + usize::from(after_target);
        if source_index < insertion_index {
            insertion_index -= 1;
        }
        let unchanged = insertion_index == source_index;
        let workspace = self.workspaces.remove(source_index);
        self.workspaces
            .insert(insertion_index.min(self.workspaces.len()), workspace);
        !unchanged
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
        let text = fs::read_to_string(path).ok()?;
        match serde_json::from_str::<PersistedState>(&text) {
            Ok(mut state) => {
                // A file from a newer build may use fields this binary does
                // not understand. Loading it would silently drop them and the
                // next save would overwrite the user's state; preserve the
                // file and start fresh instead.
                if state.version > STATE_VERSION {
                    log_broken(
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
                    .filter_map(|suffix| suffix.parse::<u64>().ok())
                    .max()
                    .unwrap_or(0);
                state.next_id = state.next_id.max(max_id + 1);
                let mut set = Self {
                    workspaces: state.workspaces,
                    active_workspace: state.active_workspace,
                    next_id: state.next_id,
                };
                for workspace in &mut set.workspaces {
                    // Only local roots use OS path semantics. A remote root is
                    // a POSIX string and must stay byte-for-byte as saved.
                    if !workspace.remote {
                        workspace.root = simplify_path(workspace.root.clone());
                    }
                }
                set.validate_active();
                Some(set)
            }
            Err(error) => {
                log_broken(path, &error.to_string());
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
        set.validate_active();
        Some(set)
    }

    /// Load state, migrate/validate it, and fall back to a workspace at
    /// `fallback_root` when the file is missing or unreadable.
    pub fn load_or_default(path: &Path, fallback_root: PathBuf) -> Self {
        if let Some(set) = Self::load(path)
            && !set.is_empty()
        {
            return set;
        }

        let mut set = Self::default();
        if set.add_local(fallback_root).is_err() {
            set.active_workspace = None;
        }
        set
    }

    pub fn save(&self, path: &Path) -> Result<(), WorkspaceError> {
        let state = PersistedState {
            version: STATE_VERSION,
            workspaces: self.workspaces.clone(),
            active_workspace: self.active_workspace.clone(),
            next_id: self.next_id,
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
        let order_changed =
            shared_workspace_order(self, baseline) != shared_workspace_order(baseline, self);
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
        if self.active_workspace != baseline.active_workspace {
            disk.active_workspace = self.active_workspace.clone();
        }
        if order_changed {
            // Apply this window's order to the workspaces both sides know,
            // while keeping entries another window added since our baseline.
            let mut wanted = Vec::with_capacity(disk.workspaces.len());
            for workspace in &self.workspaces {
                if let Some(index) = disk
                    .workspaces
                    .iter()
                    .position(|candidate| candidate.id == workspace.id)
                {
                    wanted.push(disk.workspaces.remove(index));
                }
            }
            wanted.extend(disk.workspaces);
            disk.workspaces = wanted;
        }
        disk.next_id = disk.next_id.max(self.next_id);
        disk.validate_active();
        disk
    }
}

fn shared_workspace_order<'a>(set: &'a WorkspaceSet, other: &WorkspaceSet) -> Vec<&'a str> {
    set.workspaces
        .iter()
        .filter(|workspace| {
            other
                .workspaces
                .iter()
                .any(|candidate| candidate.id == workspace.id)
        })
        .map(|workspace| workspace.id.as_str())
        .collect()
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
        let mut local = WorkspaceSet::new_default(root.clone()).unwrap();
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
