//! Workspace list, root validation and small JSON state store.
//!
//! A workspace is a local directory for now. The type is deliberately separate
//! from GPUI so remote workspaces can be added without touching the shell.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const STATE_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub root: PathBuf,
    pub created_at: u64,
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
            root,
            created_at: now_secs(),
        }
    }
}

#[derive(Debug)]
pub enum WorkspaceError {
    Missing(PathBuf),
    NotDirectory(PathBuf),
    Canonicalize(PathBuf, String),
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

    pub fn active_root(&self) -> Option<PathBuf> {
        self.active().map(|workspace| workspace.root.clone())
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
        if let Some(existing) = self
            .workspaces
            .iter()
            .find(|workspace| same_path(&workspace.root, &canonical))
        {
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

    pub fn validate_active(&mut self) {
        if self.active().is_none() {
            self.active_workspace = self
                .workspaces
                .first()
                .map(|workspace| workspace.id.clone());
        }
    }

    /// Load state, migrate/validate it, and fall back to a workspace at
    /// `fallback_root` when the file is missing or unreadable.
    pub fn load_or_default(path: &Path, fallback_root: PathBuf) -> Self {
        if let Ok(text) = fs::read_to_string(path) {
            match serde_json::from_str::<PersistedState>(&text) {
                Ok(mut state) => {
                    if !state.workspaces.is_empty() {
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
                            workspace.root = simplify_path(workspace.root.clone());
                        }
                        set.validate_active();
                        return set;
                    }
                }
                Err(error) => {
                    log_broken(path, &error.to_string());
                }
            }
        }

        let mut set = Self::default();
        if set.add_local(fallback_root).is_err() {
            set.active_workspace = None;
        }
        set
    }

    pub fn save(&self, path: &Path) -> Result<(), WorkspaceError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| WorkspaceError::Io(error.to_string()))?;
        }
        let state = PersistedState {
            version: STATE_VERSION,
            workspaces: self.workspaces.clone(),
            active_workspace: self.active_workspace.clone(),
            next_id: self.next_id,
        };
        let text = serde_json::to_string_pretty(&state)
            .map_err(|error| WorkspaceError::Io(error.to_string()))?;
        let temp = path.with_extension("json.tmp");
        fs::write(&temp, text).map_err(|error| WorkspaceError::Io(error.to_string()))?;
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&temp, path).map_err(|error| WorkspaceError::Io(error.to_string()))?;
        Ok(())
    }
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
            "hive-workspace-{name}-{}-{}",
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
            set.active().unwrap().root,
            simplify_path(fs::canonicalize(&first).unwrap())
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
            loaded.active().unwrap().root,
            simplify_path(fs::canonicalize(&root).unwrap())
        );
        let _ = fs::remove_dir_all(root);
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
