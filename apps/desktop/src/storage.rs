//! One authority for every file CobDeck keeps under its state directory.
//!
//! The shell, the workspace runtime, the connections store and remote windows
//! all need the same names. Deriving them independently made a rename a
//! four-file change and let one window write a differently named file.

use std::path::{Path, PathBuf};

pub(crate) const STATE_FILE: &str = "state.json";
pub(crate) const LAYOUTS_FILE: &str = "layouts.json";
pub(crate) const WORKSPACE_STATE_FILE: &str = "workspace-state.json";
pub(crate) const LAST_SESSION_FILE: &str = "last-session.json";
pub(crate) const RECENTS_FILE: &str = "recents.json";
pub(crate) const SSH_SESSIONS_FILE: &str = "ssh-sessions.json";
pub(crate) const KNOWN_HOSTS_FILE: &str = "known_hosts";
pub(crate) const BACKUPS_DIR: &str = "backups";
pub(crate) const REMOTE_DIR: &str = "remote";

/// `<state_dir>/state.json`.
pub(crate) fn state(state_dir: &Path) -> PathBuf {
    state_dir.join(STATE_FILE)
}

fn sibling(state_path: &Path, file: &str) -> PathBuf {
    state_path.with_file_name(file)
}

pub(crate) fn layouts(state_path: &Path) -> PathBuf {
    sibling(state_path, LAYOUTS_FILE)
}

pub(crate) fn workspace_state(state_path: &Path) -> PathBuf {
    sibling(state_path, WORKSPACE_STATE_FILE)
}

pub(crate) fn last_session(state_path: &Path) -> PathBuf {
    sibling(state_path, LAST_SESSION_FILE)
}

pub(crate) fn recents(state_path: &Path) -> PathBuf {
    sibling(state_path, RECENTS_FILE)
}

pub(crate) fn ssh_sessions(state_path: &Path) -> PathBuf {
    sibling(state_path, SSH_SESSIONS_FILE)
}

pub(crate) fn known_hosts(state_path: &Path) -> PathBuf {
    sibling(state_path, KNOWN_HOSTS_FILE)
}

pub(crate) fn backups_dir(state_path: &Path) -> PathBuf {
    sibling(state_path, BACKUPS_DIR)
}

/// Hot-exit backup for one workspace. The id is sanitized because it becomes a
/// file name; the mapping is stable for the ids `WorkspaceSet` generates.
pub(crate) fn backup(state_path: &Path, workspace_id: &str) -> PathBuf {
    backups_dir(state_path).join(format!(
        "{}.json",
        safe_component(workspace_id, |ch| ch.is_ascii_alphanumeric()
            || ch == '-'
            || ch == '_')
    ))
}

/// `remote/<user>@<host>-<port>/state.json`, beside the local `state.json`.
/// Characters that cannot appear in one path component are replaced, so a
/// host name can never escape the remote subtree. When replacement changed
/// the identity, a stable hash of the canonical identity is appended so
/// `a/b` and `a_b` (or `::1` and `__1`) cannot share state. Hosts compare
/// case-insensitively, matching `SavedSession::matches`.
pub(crate) fn remote_state_path(
    global_state_path: &Path,
    user: &str,
    host: &str,
    port: u16,
) -> PathBuf {
    let base = global_state_path.parent().unwrap_or_else(|| Path::new("."));
    let identity = format!("{user}@{}", host.to_ascii_lowercase());
    let safe = safe_component(&identity, |ch| {
        ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '@')
    });
    let component = if safe == identity {
        format!("{safe}-{port}")
    } else {
        format!("{safe}-{:016x}-{port}", stable_hash(&identity))
    };
    base.join(REMOTE_DIR).join(component).join(STATE_FILE)
}

/// FNV-1a, used only to disambiguate sanitized state-directory names.
fn stable_hash(value: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn safe_component(value: &str, allowed: impl Fn(char) -> bool) -> String {
    value
        .chars()
        .map(|ch| if allowed(ch) { ch } else { '_' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_file_is_a_sibling_of_the_state_file() {
        let root = Path::new("/tmp/cobdeck/state.json");
        assert_eq!(layouts(root), Path::new("/tmp/cobdeck/layouts.json"));
        assert_eq!(
            workspace_state(root),
            Path::new("/tmp/cobdeck/workspace-state.json")
        );
        assert_eq!(
            last_session(root),
            Path::new("/tmp/cobdeck/last-session.json")
        );
        assert_eq!(recents(root), Path::new("/tmp/cobdeck/recents.json"));
        assert_eq!(
            ssh_sessions(root),
            Path::new("/tmp/cobdeck/ssh-sessions.json")
        );
        assert_eq!(known_hosts(root), Path::new("/tmp/cobdeck/known_hosts"));
        assert_eq!(backups_dir(root), Path::new("/tmp/cobdeck/backups"));
        assert_eq!(
            state(Path::new("/tmp/cobdeck")),
            Path::new("/tmp/cobdeck/state.json")
        );
    }

    #[test]
    fn a_workspace_id_becomes_a_safe_backup_name() {
        assert_eq!(
            backup(Path::new("/tmp/cobdeck/state.json"), "w12"),
            Path::new("/tmp/cobdeck/backups/w12.json")
        );
        // Path separators and dots cannot escape the backups directory.
        assert_eq!(
            backup(Path::new("/tmp/cobdeck/state.json"), "../w1"),
            Path::new("/tmp/cobdeck/backups/___w1.json")
        );
    }

    #[test]
    fn remote_state_is_scoped_to_the_account_and_port() {
        let base = PathBuf::from("/tmp/cobdeck/state.json");
        let path = remote_state_path(&base, "root", "example.com", 2222);
        assert!(path.ends_with("remote/root@example.com-2222/state.json"));

        // A host name cannot introduce a new directory component, and a
        // sanitized identity must not collide with a host literally named
        // `a_b`.
        let sanitized = remote_state_path(&base, "root", "a/b", 22);
        let literal = remote_state_path(&base, "root", "a_b", 22);
        assert!(
            sanitized
                .to_string_lossy()
                .replace('\\', "/")
                .contains("remote/root@a_b-")
        );
        assert_ne!(sanitized, literal);

        // Host names compare case-insensitively; an IPv6 literal is hashed
        // rather than silently colliding with `__1`.
        assert_eq!(
            remote_state_path(&base, "root", "Example.COM", 22),
            remote_state_path(&base, "root", "example.com", 22)
        );
        assert_ne!(
            remote_state_path(&base, "root", "::1", 22),
            remote_state_path(&base, "root", "__1", 22)
        );
    }
}
