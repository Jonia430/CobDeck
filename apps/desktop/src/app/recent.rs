//! Recent workspaces belong to the selected host and account.

use super::DeckApp;
use crate::last_session::HostIdentity;
use crate::prefs;
use cob_connections::{RecentEntry, RecentStore};
use cob_workspace::Workspace;
use std::path::{Path, PathBuf};

/// Recent workspace history lives beside `workspaces.json` in the state
/// directory of the active host, so the local window and each remote host keep
/// their own list without a separate preference.
pub(super) fn recent_workspaces_path(workspaces_path: &Path) -> PathBuf {
    workspaces_path.with_file_name("recents.json")
}

/// The text a recent entry puts into the add-workspace input. `None` means
/// the entry carries no usable path.
pub(super) fn recent_entry_input(entry: &RecentEntry) -> Option<String> {
    match entry {
        RecentEntry::Local { root, .. } => {
            (!root.as_os_str().is_empty()).then(|| root.to_string_lossy().into_owned())
        }
        RecentEntry::Ssh { path, .. } => (!path.is_empty()).then(|| path.clone()),
    }
}

/// Whether an entry belongs to the active host's scope: local entries only in
/// a local window, SSH entries only on the host they were recorded for.
pub(super) fn recent_entry_matches_scope(
    entry: &RecentEntry,
    is_remote: bool,
    host: Option<&HostIdentity>,
) -> bool {
    if !is_remote {
        return matches!(entry, RecentEntry::Local { .. });
    }
    let Some(host) = host.and_then(HostIdentity::ssh) else {
        return false;
    };
    matches!(
        entry,
        RecentEntry::Ssh {
            user,
            host: entry_host,
            port,
            ..
        } if user == &host.user
            && entry_host.eq_ignore_ascii_case(&host.host)
            && *port == host.port
    )
}

pub(super) fn load_recent_store(path: &Path) -> RecentStore {
    let loaded = RecentStore::load(path);
    for warning in &loaded.warnings {
        log::warn!("1.0 recent workspaces: {}", warning.message);
    }
    loaded.store
}

/// Load the history file for one scope. A state directory that has never
/// written one is seeded with the workspaces that are already open; an
/// existing file is authoritative even when it lists nothing, so deleting
/// every entry sticks across dialogs.
pub(super) fn load_recent_workspaces_for_scope(
    path: &Path,
    workspaces: &[Workspace],
    is_remote: bool,
    host: Option<&HostIdentity>,
) -> RecentStore {
    let file_existed = match std::fs::metadata(path) {
        Ok(_) => true,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    };
    let mut store = load_recent_store(path);
    if !file_existed {
        // `record_*` inserts at the front, so walk backwards to keep the
        // sidebar's order.
        for workspace in workspaces.iter().rev() {
            if is_remote {
                if let (Some(host), Some(root)) =
                    (host.and_then(HostIdentity::ssh), workspace.remote_root())
                {
                    store.record_ssh(&host.user, &host.host, host.port, root, None);
                }
            } else if let Some(root) = workspace.local_root() {
                store.record_local(root.to_path_buf());
            }
        }
        if !store.is_empty()
            && let Err(error) = store.save(path)
        {
            log::warn!("1.0 recent workspaces: save failed: {error}");
        }
    }
    store
}

#[cfg(test)]
mod recent_workspace_tests {
    use std::path::{Path, PathBuf};

    use cob_connections::{RecentEntry, RecentStore};
    use cob_workspace::WorkspaceSet;

    use super::{
        HostIdentity, load_recent_workspaces_for_scope, recent_entry_input,
        recent_entry_matches_scope, recent_workspaces_path,
    };

    #[test]
    fn recent_history_lives_beside_workspaces_json() {
        assert_eq!(
            recent_workspaces_path(Path::new("/state/workspaces.json")),
            PathBuf::from("/state/recents.json")
        );
        assert_eq!(
            recent_workspaces_path(Path::new("/state/remote/u@h-22/workspaces.json")),
            PathBuf::from("/state/remote/u@h-22/recents.json")
        );
    }

    #[test]
    fn recent_entries_match_only_their_own_scope() {
        let local = RecentEntry::Local {
            opened_at_ms: 0,
            root: PathBuf::from("/work/app"),
        };
        let remote = RecentEntry::Ssh {
            opened_at_ms: 0,
            user: "alice".into(),
            host: "Example.COM".into(),
            port: 2222,
            path: "/srv/app".into(),
            ip: None,
        };
        let host = HostIdentity::new("alice", "example.com", 2222);

        assert!(recent_entry_matches_scope(&local, false, None));
        assert!(!recent_entry_matches_scope(&local, true, Some(&host)));
        assert!(!recent_entry_matches_scope(&remote, false, None));
        assert!(recent_entry_matches_scope(&remote, true, Some(&host)));
        assert!(!recent_entry_matches_scope(&remote, true, None));
        assert!(!recent_entry_matches_scope(
            &remote,
            true,
            Some(&HostIdentity::new("alice", "example.com", 22))
        ));
        assert!(!recent_entry_matches_scope(
            &remote,
            true,
            Some(&HostIdentity::new("bob", "example.com", 2222))
        ));

        assert_eq!(recent_entry_input(&local).as_deref(), Some("/work/app"));
        assert_eq!(recent_entry_input(&remote).as_deref(), Some("/srv/app"));
        let empty_remote = RecentEntry::Ssh {
            opened_at_ms: 0,
            user: "alice".into(),
            host: "example.com".into(),
            port: 22,
            path: String::new(),
            ip: None,
        };
        assert_eq!(recent_entry_input(&empty_remote), None);
    }

    #[test]
    fn missing_history_seeds_from_open_workspaces_and_is_never_reseeded() {
        let dir = tempfile::tempdir().unwrap();
        let first_dir = dir.path().join("alpha");
        let second_dir = dir.path().join("beta");
        std::fs::create_dir_all(&first_dir).unwrap();
        std::fs::create_dir_all(&second_dir).unwrap();

        let mut set = WorkspaceSet::default();
        let first = set.add_local(first_dir).unwrap();
        let second = set.add_local(second_dir).unwrap();

        let path = dir.path().join("recents.json");
        let seeded = load_recent_workspaces_for_scope(&path, set.workspaces(), false, None);
        assert_eq!(seeded.entries().len(), 2);
        // The store lists newest first; seeding keeps the sidebar's order.
        assert_eq!(seeded.entries()[0].local_root(), first.local_root());
        assert_eq!(seeded.entries()[1].local_root(), second.local_root());
        assert!(path.exists());

        RecentStore::default().save(&path).unwrap();
        let reloaded = load_recent_workspaces_for_scope(&path, set.workspaces(), false, None);
        assert!(reloaded.is_empty());
    }

    #[test]
    fn missing_remote_history_seeds_remote_workspaces_for_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let mut set = WorkspaceSet::default();
        set.add_remote("/srv/app").unwrap();
        let host = HostIdentity::new("alice", "example.com", 22);
        let path = dir.path().join("recents.json");

        let seeded = load_recent_workspaces_for_scope(&path, set.workspaces(), true, Some(&host));
        assert_eq!(seeded.entries().len(), 1);
        assert_eq!(seeded.entries()[0].display(), "alice@example.com:/srv/app");

        // The shared loader keeps every entry; the dialog filters by scope.
        let local_scope: Vec<_> = seeded
            .entries()
            .iter()
            .filter(|entry| recent_entry_matches_scope(entry, false, None))
            .collect();
        assert!(local_scope.is_empty());
    }
}

impl DeckApp {
    pub(super) fn recent_workspaces_path(&self) -> PathBuf {
        if self.local_host.is_some() && !self.is_remote() {
            return recent_workspaces_path(&prefs::workspaces_path());
        }
        recent_workspaces_path(&self.host.workspaces_path)
    }

    /// Record a workspace that was just opened or added. The store is re-read
    /// before saving so another window's entries survive.
    pub(super) fn remember_recent_workspace(&mut self, workspace: &Workspace) {
        let path = self.recent_workspaces_path();
        let mut store = load_recent_workspaces_for_scope(
            &path,
            self.host.workspaces.workspaces(),
            self.is_remote(),
            self.active_host.as_ref(),
        );
        match self.active_host.as_ref() {
            Some(HostIdentity::Ssh(host)) if let Some(root) = workspace.remote_root() => {
                store.record_ssh(&host.user, &host.host, host.port, root, None);
            }
            Some(HostIdentity::Local) if let Some(root) = workspace.local_root() => {
                store.record_local(root.to_path_buf());
            }
            _ => return,
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        store.touch_front(now.as_millis() as u64);
        if let Err(error) = store.save(&path) {
            log::warn!("saving recent workspaces: {error}");
        }
    }
}
