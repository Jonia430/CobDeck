//! One authority for every file CobDeck keeps under its state directory.
//!
//! The shell, the workspace runtime, the connections store and remote windows
//! all need the same names. Deriving them independently made a rename a
//! four-file change and let one window write a differently named file.

use std::path::{Path, PathBuf};

use cob_brand::{LEGACY_SLUG, SLUG, STATE_DIR_ENV};

/// Resolve `state.json`, preferring the per-user config directory and falling
/// back to a portable directory beside the executable or in the cwd.
///
/// Every candidate first gets the pre-rename directory copied into it, so an
/// upgrade keeps workspaces, saved sessions and settings instead of silently
/// starting from scratch.
pub(crate) fn state_path() -> PathBuf {
    // An explicit `COBDECK_STATE_DIR` wins: portable installs and automated
    // smoke/benchmark runs keep every file the app writes in one isolated
    // directory. It is also the variable the app hands to child shells.
    if let Some(dir) = state_dir_override() {
        if writable_dir(&dir) {
            return state(&dir);
        }
        log::warn!(
            "ignoring {}={}: the directory is not writable",
            STATE_DIR_ENV,
            dir.display()
        );
    }
    if let Some(config) = dirs::config_dir() {
        if let Some(path) = state_path_under(&config, SLUG, LEGACY_SLUG) {
            return path;
        }
    }
    let current = format!(".{SLUG}");
    let legacy = format!(".{LEGACY_SLUG}");
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from))
        && let Some(path) = state_path_under(&exe_dir, &current, &legacy)
    {
        return path;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    state_path_under(&cwd, &current, &legacy).unwrap_or_else(|| state(&cwd.join(current)))
}

/// First writable location for a runtime file (log, panic log). Logs
/// deliberately stay in the per-user *local* data directory rather than the
/// roaming config directory that holds `state.json`: they are noisy,
/// per-machine and must never be synced. `COBDECK_STATE_DIR` still wins so a
/// portable or automated run keeps everything in one directory.
pub(crate) fn runtime_file(name: &str) -> Option<PathBuf> {
    if let Some(dir) = state_dir_override()
        && std::fs::create_dir_all(&dir).is_ok()
    {
        return Some(dir.join(name));
    }
    let mut candidates = Vec::new();
    if let Some(dir) = dirs::data_local_dir() {
        candidates.push(dir.join(SLUG).join(name));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(cob_brand::HIDDEN_DIR).join(name));
    }
    if let Ok(dir) = std::env::current_dir() {
        candidates.push(dir.join(cob_brand::HIDDEN_DIR).join(name));
    }
    candidates.into_iter().find(|path| {
        path.parent().is_some_and(|parent| writable_dir(parent))
            && std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .is_ok()
    })
}

/// `COBDECK_STATE_DIR` when it names a directory; empty values are ignored so
/// an unset-but-present variable (some shells inherit one) is not treated as
/// the current directory.
pub(crate) fn state_dir_override() -> Option<PathBuf> {
    state_dir_override_from(std::env::var_os(STATE_DIR_ENV))
}

pub(crate) fn state_dir_override_from(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// Pick `<base>/<name>/state.json` when that directory is writable, migrating
/// data from `<base>/<legacy>` first.
pub(crate) fn state_path_under(base: &Path, name: &str, legacy: &str) -> Option<PathBuf> {
    let dir = base.join(name);
    if !writable_dir(&dir) {
        return None;
    }
    migrate_legacy_state(&base.join(legacy), &dir);
    Some(state(&dir))
}

/// Copy a pre-rename state directory once. Existing files in the new
/// directory always win, so a partially migrated or newer install is kept.
pub(crate) fn migrate_legacy_state(legacy: &Path, current: &Path) {
    if state(current).exists() || !legacy.is_dir() {
        return;
    }
    match copy_missing(legacy, current) {
        Ok(0) => {}
        Ok(copied) => log::info!(
            "{}: migrated {copied} file(s) from {}",
            cob_brand::NAME,
            legacy.display()
        ),
        Err(error) => log::warn!(
            "{}: could not migrate state from {}: {error}",
            cob_brand::NAME,
            legacy.display()
        ),
    }
}

/// Recursively copy files that do not exist yet, returning how many were
/// written. Directories are created as needed.
fn copy_missing(source: &Path, target: &Path) -> std::io::Result<usize> {
    std::fs::create_dir_all(target)?;
    let mut copied = 0;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copied += copy_missing(&from, &to)?;
        } else if file_type.is_file() && !to.exists() {
            std::fs::copy(&from, &to)?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// Some sandboxed/portable launches cannot write to AppData even though the
/// directory can be created. Probe with a real file before choosing the path.
pub(crate) fn writable_dir(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".write-probe");
    match std::fs::write(&probe, b"probe") {
        Ok(()) => {
            let _ = std::fs::remove_file(probe);
            true
        }
        Err(_) => false,
    }
}

pub(crate) const STATE_FILE: &str = "state.json";
pub(crate) const LAYOUTS_FILE: &str = "layouts.json";
pub(crate) const WORKSPACE_STATE_FILE: &str = "workspace-state.json";
pub(crate) const LAST_SESSION_FILE: &str = "last-session.json";
pub(crate) const RECENTS_FILE: &str = "recents.json";
pub(crate) const SSH_SESSIONS_FILE: &str = "ssh-sessions.json";
pub(crate) const COMMAND_HISTORY_FILE: &str = "command-history.json";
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

/// `<state_dir>/themes/`: user theme files live beside the settings they are
/// selected in.
pub(crate) fn themes_dir(state_path: &Path) -> PathBuf {
    state_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("themes")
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

/// `<state_dir>/command-history.json`. The first version's single file; kept
/// only so [`migrate_command_history`] can move it to `history/local.json`.
pub(crate) fn command_history(state_path: &Path) -> PathBuf {
    sibling(state_path, COMMAND_HISTORY_FILE)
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
    base.join(REMOTE_DIR)
        .join(remote_component(user, host, port))
        .join(STATE_FILE)
}

/// One safe path component for a remote identity. The same rule as
/// `remote_state_path`, so `remote/` and `history/` name a host identically.
fn remote_component(user: &str, host: &str, port: u16) -> String {
    let identity = format!("{user}@{}", host.to_ascii_lowercase());
    let safe = safe_component(&identity, |ch| {
        ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '@')
    });
    if safe == identity {
        format!("{safe}-{port}")
    } else {
        format!("{safe}-{:016x}-{port}", stable_hash(&identity))
    }
}

/// `history/` beside the other state files: shell history lives inside the
/// app's own directory, never in the system shell configuration.
pub(crate) fn history_dir(state_path: &Path) -> PathBuf {
    state_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("history")
}

/// `history/local.json`: commands typed on this machine.
pub(crate) fn local_history_file(state_path: &Path) -> PathBuf {
    history_dir(state_path).join("local.json")
}

/// `history/<user>@<host>-<port>.json`: commands typed on one SSH host.
pub(crate) fn history_file(state_path: &Path, user: &str, host: &str, port: u16) -> PathBuf {
    history_dir(state_path).join(format!("{}.json", remote_component(user, host, port)))
}

/// Move the first version's single `command-history.json` to
/// `history/local.json`. It mixed local commands with ones imported from
/// remote hosts; the remote half is imported again per host on the next
/// connection, so keeping the copy as the local list loses nothing.
pub(crate) fn migrate_command_history(state_path: &Path) {
    let old = command_history(state_path);
    let new = local_history_file(state_path);
    if new.exists() || !old.exists() {
        return;
    }
    if let Some(dir) = new.parent()
        && std::fs::create_dir_all(dir).is_err()
    {
        return;
    }
    if std::fs::rename(&old, &new).is_ok() {
        log::info!("command history: moved to {}", new.display());
        return;
    }
    match std::fs::copy(&old, &new) {
        Ok(_) => {
            let _ = std::fs::remove_file(&old);
            log::info!("command history: copied to {}", new.display());
        }
        Err(error) => log::warn!("command history: cannot migrate {}: {error}", old.display()),
    }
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
        assert_eq!(
            command_history(root),
            Path::new("/tmp/cobdeck/command-history.json")
        );
        assert_eq!(backups_dir(root), Path::new("/tmp/cobdeck/backups"));
        assert_eq!(
            local_history_file(root),
            Path::new("/tmp/cobdeck/history/local.json")
        );
        assert_eq!(
            history_file(root, "root", "Example.COM", 2222),
            Path::new("/tmp/cobdeck/history/root@example.com-2222.json")
        );
        assert_eq!(
            state(Path::new("/tmp/cobdeck")),
            Path::new("/tmp/cobdeck/state.json")
        );
    }

    #[test]
    fn a_host_name_cannot_escape_the_history_directory() {
        let root = Path::new("/tmp/cobdeck/state.json");
        let hostile = history_file(root, "root", "a/b", 22);
        let literal = history_file(root, "root", "a_b", 22);
        assert_eq!(hostile.parent(), Some(Path::new("/tmp/cobdeck/history")));
        assert_ne!(hostile, literal);
    }

    #[test]
    fn the_first_history_file_moves_to_the_local_scope() {
        let dir =
            std::env::temp_dir().join(format!("cobdeck-history-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state_path = dir.join("state.json");
        let old = command_history(&state_path);
        std::fs::write(&old, br#"{"commands":["ll"]}"#).unwrap();

        migrate_command_history(&state_path);

        assert!(!old.exists());
        assert_eq!(
            std::fs::read(local_history_file(&state_path)).unwrap(),
            br#"{"commands":["ll"]}"#
        );
        // A second call leaves the migrated file untouched.
        std::fs::write(local_history_file(&state_path), b"kept").unwrap();
        migrate_command_history(&state_path);
        assert_eq!(
            std::fs::read(local_history_file(&state_path)).unwrap(),
            b"kept"
        );
        let _ = std::fs::remove_dir_all(&dir);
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
    fn legacy_state_directory_is_copied_once() {
        let root = std::env::temp_dir().join(format!("cobdeck-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let legacy = root.join(LEGACY_SLUG);
        let current = root.join(SLUG);
        std::fs::create_dir_all(legacy.join("nested")).unwrap();
        std::fs::write(legacy.join("state.json"), b"old-state").unwrap();
        std::fs::write(legacy.join("settings.json"), b"old-settings").unwrap();
        std::fs::write(legacy.join("nested").join("extra"), b"extra").unwrap();

        migrate_legacy_state(&legacy, &current);

        assert_eq!(
            std::fs::read(current.join("state.json")).unwrap(),
            b"old-state"
        );
        assert_eq!(
            std::fs::read(current.join("settings.json")).unwrap(),
            b"old-settings"
        );
        assert_eq!(
            std::fs::read(current.join("nested").join("extra")).unwrap(),
            b"extra"
        );

        // A state file that already exists in the new location is never
        // replaced by the legacy copy.
        std::fs::write(current.join("state.json"), b"new-state").unwrap();
        std::fs::write(legacy.join("state.json"), b"stale-state").unwrap();
        migrate_legacy_state(&legacy, &current);
        assert_eq!(
            std::fs::read(current.join("state.json")).unwrap(),
            b"new-state"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn state_path_uses_the_product_slug_and_migrates() {
        let root = std::env::temp_dir().join(format!("cobdeck-state-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let legacy = root.join(LEGACY_SLUG);
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("state.json"), b"state").unwrap();

        let path = state_path_under(&root, SLUG, LEGACY_SLUG).unwrap();

        assert_eq!(path, root.join(SLUG).join("state.json"));
        assert_eq!(std::fs::read(&path).unwrap(), b"state");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn state_dir_override_ignores_an_empty_value() {
        assert_eq!(state_dir_override_from(None), None);
        assert_eq!(
            state_dir_override_from(Some(std::ffi::OsString::new())),
            None
        );
        assert_eq!(
            state_dir_override_from(Some(std::ffi::OsString::from("D:\\tmp\\cobdeck"))),
            Some(PathBuf::from("D:\\tmp\\cobdeck"))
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
