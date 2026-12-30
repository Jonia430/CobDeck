//! On-disk compatibility and recovery for recent targets and SSH profiles.
//! Authentication material stays opaque throughout loading and migration.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{
    LoadWarning, Loaded, MAX_RECENT, RECENT_VERSION, RecentStore, SESSIONS_VERSION, SavedAuth,
    SavedSessions,
};

impl RecentStore {
    /// Load recents and report any recovery.
    ///
    /// A missing file is a first run. Report read errors in [`Loaded::warnings`]
    /// and move malformed or unsupported data aside when possible.
    pub fn load(path: &Path) -> Loaded<Self> {
        let mut loaded = read_json(path, "recent", RECENT_VERSION, |store: &Self| store.version);
        loaded.store.entries.truncate(MAX_RECENT);
        loaded.store.version = RECENT_VERSION;
        loaded
    }

    /// Backwards-compatible loader for callers that do not present notices.
    pub fn load_or_default(path: &Path) -> Self {
        Self::load(path).store
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut store = self.clone();
        store.version = RECENT_VERSION;
        store.entries.truncate(MAX_RECENT);
        write_json(path, &store)
    }
}

impl SavedSessions {
    /// Load saved profiles and report any recovery. See [`RecentStore::load`].
    pub fn load(path: &Path) -> Loaded<Self> {
        let mut loaded = read_json(path, "SSH session", SESSIONS_VERSION, |store: &Self| {
            store.version
        });
        let store = &mut loaded.store;
        let max_id = store
            .sessions
            .iter()
            .filter_map(|session| session.id.strip_prefix('s'))
            .filter_map(|suffix| suffix.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        let max_one_key_id = store
            .one_keys
            .iter()
            .filter_map(|key| key.id.strip_prefix('k'))
            .filter_map(|suffix| suffix.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        store.next_id = store.next_id.max(max_id.saturating_add(1));
        store.next_one_key_id = store.next_one_key_id.max(max_one_key_id.saturating_add(1));
        store.version = SESSIONS_VERSION;
        loaded
    }

    /// Backwards-compatible loader for callers that do not present notices.
    pub fn load_or_default(path: &Path) -> Self {
        Self::load(path).store
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let mut store = self.clone();
        store.version = SESSIONS_VERSION;
        write_json(path, &store)
    }
}

impl<'de> Deserialize<'de> for SavedAuth {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum Wire {
            Password {
                #[serde(default)]
                secret: Option<cob_secret::Ciphertext>,
            },
            Key {
                path: PathBuf,
                #[serde(default)]
                passphrase: Option<cob_secret::Ciphertext>,
            },
            /// SSH Agent was removed as a connection method. Keep parsing old
            /// profiles so the rest of the saved-host list remains available;
            /// the migrated profile asks for a password on its next connect.
            Agent,
            OneKey {
                key_id: String,
            },
        }

        Ok(match Wire::deserialize(deserializer)? {
            Wire::Password { secret } => SavedAuth::Password { secret },
            Wire::Key { path, passphrase } => SavedAuth::Key { path, passphrase },
            Wire::Agent => SavedAuth::Password { secret: None },
            Wire::OneKey { key_id } => SavedAuth::OneKey { key_id },
        })
    }
}

/// The same recovery path handles older files, missing stores and rejected
/// schemas. Only a supported store reaches its version-specific repairs.
fn read_json<T: DeserializeOwned + Default>(
    path: &Path,
    label: &str,
    supported: u32,
    version: impl FnOnce(&T) -> u32,
) -> Loaded<T> {
    let (bytes, mut warnings) = read_bytes(path, label);
    let store = match bytes {
        None => T::default(),
        Some(bytes) => match serde_json::from_slice::<T>(&bytes) {
            Ok(store) => {
                let seen = version(&store);
                if seen > supported {
                    let reason = format!("version {seen} is newer than this build's {supported}");
                    warnings.push(broken_warning(path, label, &reason));
                    T::default()
                } else {
                    store
                }
            }
            Err(error) => {
                warnings.push(invalid_json(path, label, &error));
                T::default()
            }
        },
    };
    Loaded { store, warnings }
}

/// Read one store. A missing file is a first run, not a problem to report.
fn read_bytes(path: &Path, label: &str) -> (Option<Vec<u8>>, Vec<LoadWarning>) {
    match fs::read(path) {
        Ok(bytes) => (Some(bytes), Vec::new()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (None, Vec::new()),
        Err(error) => (
            None,
            vec![LoadWarning {
                path: path.to_path_buf(),
                backup: None,
                message: format!("{label} state could not be read: {error}"),
            }],
        ),
    }
}

// Serde errors can quote arbitrary field values, including a misplaced
// ciphertext. Neither a log entry nor a user-facing notice needs the value.
fn invalid_json(path: &Path, label: &str, error: &serde_json::Error) -> LoadWarning {
    let reason = format!("JSON at line {}, column {}", error.line(), error.column());
    broken_warning(path, label, &reason)
}

fn broken_warning(path: &Path, label: &str, error: &str) -> LoadWarning {
    let backup = backup_broken(path, label, error);
    let message = match &backup {
        Some(backup) => format!(
            "{label} state was invalid ({error}) and was moved to {}",
            backup.display()
        ),
        None => format!("{label} state was invalid ({error}) and could not be backed up"),
    };
    LoadWarning {
        path: path.to_path_buf(),
        backup,
        message,
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
    cob_persist::write_atomic(path, text.as_bytes()).map_err(|error| error.to_string())
}

/// Move an unusable store aside. Returns the backup path when the rename
/// succeeded, so the load result can point the user at it.
fn backup_broken(path: &Path, label: &str, error: &str) -> Option<PathBuf> {
    match cob_persist::move_aside(path) {
        Ok(backup) => {
            log::warn!(
                "{label} state was invalid ({error}); moved to {}",
                backup.display()
            );
            Some(backup)
        }
        Err(rename_error) => {
            log::warn!(
                "{label} state was invalid ({error}) and could not be moved aside ({rename_error})"
            );
            None
        }
    }
}
