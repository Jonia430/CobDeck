//! Durable connection history for the desktop shell.
//!
//! Two small stores live here:
//!
//! - [`RecentStore`] remembers the last [`MAX_RECENT`] workspace targets. A
//!   target is either a local folder or an SSH account plus its remote working
//!   directory, so the add-workspace dialog can offer both.
//! - [`SavedSessions`] remembers SSH profiles and reusable OneKeys. Passwords
//!   and key passphrases are stored as [`cob_secret`] ciphertext; the plaintext
//!   never enters the serialized file.
//!
//! Both types are UI-independent and safe to test without GPUI.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use cob_secret::SecretError;

pub const MAX_RECENT: usize = 10;

const RECENT_VERSION: u32 = 1;
const SESSIONS_VERSION: u32 = 2;

/// A problem found while loading a persisted store.
///
/// The store still loads (with defaults, or with the entries that could be
/// read); the broken file is moved aside and named by `backup`. The desktop
/// shell should surface [`Loaded::warnings`] instead of letting the loss be a
/// log-only event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadWarning {
    /// The file that was read.
    pub path: PathBuf,
    /// Where the unreadable file was moved, when the backup succeeded.
    pub backup: Option<PathBuf>,
    /// Human-readable reason, suitable for a notice.
    pub message: String,
}

/// A store plus any non-fatal problems found while loading it.
#[derive(Clone, Debug)]
pub struct Loaded<T> {
    pub store: T,
    pub warnings: Vec<LoadWarning>,
}

impl<T> Loaded<T> {
    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty()
    }

    /// Drop the warnings and keep only the store, for callers that do not
    /// present a notice.
    pub fn into_store(self) -> T {
        self.store
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecentEntry {
    /// A local workspace root.
    Local {
        root: PathBuf,
        #[serde(default)]
        opened_at_ms: u64,
    },
    /// An SSH shell and the remote directory it started in.
    Ssh {
        user: String,
        host: String,
        port: u16,
        #[serde(default)]
        opened_at_ms: u64,
        /// Remote working directory reported by `pwd`. Empty when unknown.
        #[serde(default)]
        path: String,
        /// Peer address from the last successful connection.
        #[serde(default)]
        ip: Option<String>,
    },
}

impl RecentEntry {
    /// Legacy lists have no cross-host ordering; keep their relative order.
    pub fn opened_at_ms(&self) -> u64 {
        match self {
            Self::Local { opened_at_ms, .. } | Self::Ssh { opened_at_ms, .. } => *opened_at_ms,
        }
    }

    fn matches_ssh(&self, user: &str, host: &str, port: u16, path: &str) -> bool {
        matches!(self, Self::Ssh {
            user: existing_user, host: existing_host, port: existing_port, path: existing_path, ..
        } if existing_user == user && existing_host.eq_ignore_ascii_case(host)
            && *existing_port == port && same_remote_path(existing_path, path))
    }

    pub fn is_ssh(&self) -> bool {
        matches!(self, Self::Ssh { .. })
    }

    pub fn local_root(&self) -> Option<&Path> {
        match self {
            Self::Local { root, .. } => Some(root),
            Self::Ssh { .. } => None,
        }
    }

    /// The text shown for the target. SSH entries append `(ip)` when a peer
    /// address is known so two hosts with the same name/path stay distinct.
    pub fn display(&self) -> String {
        match self {
            Self::Local { root, .. } => root.display().to_string(),
            Self::Ssh {
                user,
                host,
                port,
                path,
                ip,
                ..
            } => format_ssh_target(user, host, *port, path, ip.as_deref()),
        }
    }
}

fn format_ssh_target(user: &str, host: &str, port: u16, path: &str, ip: Option<&str>) -> String {
    let mut text = format!("{user}@{host}");
    if port != 22 {
        text.push(':');
        text.push_str(&port.to_string());
    }
    if !path.is_empty() {
        text.push(':');
        text.push_str(path);
    }
    if let Some(ip) = ip.filter(|ip| !ip.is_empty() && !ip.eq_ignore_ascii_case(host)) {
        text.push_str(" (");
        text.push_str(ip);
        text.push(')');
    }
    text
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecentStore {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: Vec<RecentEntry>,
}

impl Default for RecentStore {
    fn default() -> Self {
        Self {
            version: RECENT_VERSION,
            entries: Vec::new(),
        }
    }
}

impl RecentStore {
    pub fn entries(&self) -> &[RecentEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Stamp an explicit visit separately from recording/importing a list.
    /// A repeat visit to the first entry can change its position globally.
    pub fn touch_front(&mut self, now_ms: u64) {
        if let Some(
            RecentEntry::Local { opened_at_ms, .. } | RecentEntry::Ssh { opened_at_ms, .. },
        ) = self.entries.first_mut()
        {
            *opened_at_ms = now_ms;
        }
    }

    /// Move `root` to the front, or add it. Returns whether the store changed.
    pub fn record_local(&mut self, root: PathBuf) -> bool {
        if root.as_os_str().is_empty() {
            return false;
        }
        if let Some(index) = self.entries.iter().position(|entry| match entry {
            RecentEntry::Local { root: existing, .. } => same_path(existing, &root),
            RecentEntry::Ssh { .. } => false,
        }) {
            if index == 0 {
                return false;
            }
            let entry = self.entries.remove(index);
            self.entries.insert(0, entry);
            return true;
        }
        self.entries.insert(
            0,
            RecentEntry::Local {
                root,
                opened_at_ms: 0,
            },
        );
        self.entries.truncate(MAX_RECENT);
        true
    }

    /// Drop one entry (the recent list has no other way to get rid of a
    /// workspace whose folder was deleted or a host that no longer exists).
    pub fn forget(&mut self, entry: &RecentEntry) -> bool {
        // A second window may have updated the timestamp or peer address
        // while this list was visible. Neither belongs to the target identity.
        let Some(index) = self.entries.iter().position(|existing| match entry {
            RecentEntry::Local { root, .. } => existing
                .local_root()
                .is_some_and(|path| same_path(root, path)),
            RecentEntry::Ssh {
                user,
                host,
                port,
                path,
                ..
            } => existing.matches_ssh(user, host, *port, path),
        }) else {
            return false;
        };
        self.entries.remove(index);
        true
    }

    /// Move an SSH target to the front, updating its remote path and peer IP.
    pub fn record_ssh(
        &mut self,
        user: &str,
        host: &str,
        port: u16,
        path: &str,
        ip: Option<&str>,
    ) -> bool {
        let user = user.trim();
        let host = host.trim();
        let path = path.trim();
        if user.is_empty() || host.is_empty() {
            return false;
        }
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.matches_ssh(user, host, port, path))
        {
            let mut entry = self.entries.remove(index);
            let mut changed = index != 0;
            if let RecentEntry::Ssh {
                path: existing_path,
                ip: existing_ip,
                ..
            } = &mut entry
            {
                if existing_path != path {
                    *existing_path = path.to_string();
                    changed = true;
                }
                // A transient DNS failure should not erase the last known
                // address that the picker uses to tell hosts apart.
                if let Some(ip) = ip {
                    let next_ip = Some(ip.to_string());
                    if *existing_ip != next_ip {
                        *existing_ip = next_ip;
                        changed = true;
                    }
                }
            }
            self.entries.insert(0, entry);
            return changed;
        }
        self.entries.insert(
            0,
            RecentEntry::Ssh {
                opened_at_ms: 0,
                user: user.to_string(),
                host: host.to_string(),
                port,
                path: path.to_string(),
                ip: ip.map(str::to_string),
            },
        );
        self.entries.truncate(MAX_RECENT);
        true
    }

    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.entries.len() {
            return false;
        }
        self.entries.remove(index);
        true
    }

    /// Load recents and report any recovery.
    ///
    /// A missing file is a first run and produces no warning. An unreadable or
    /// malformed file is moved aside and described in
    /// [`Loaded::warnings`] so the shell can tell the user instead of losing
    /// the list silently.
    pub fn load(path: &Path) -> Loaded<Self> {
        let (bytes, mut warnings) = read_bytes(path, "recent");
        let Some(bytes) = bytes else {
            return Loaded {
                store: Self::default(),
                warnings,
            };
        };
        let store = match serde_json::from_slice::<Self>(&bytes) {
            Ok(mut store) => {
                // A newer build may store fields this binary does not know.
                // Loading and re-saving would erase them, so keep the file
                // untouched and start with an empty list instead.
                if store.version > RECENT_VERSION {
                    warnings.push(broken_warning(
                        path,
                        "recent",
                        &format!(
                            "version {} is newer than this build's {RECENT_VERSION}",
                            store.version
                        ),
                    ));
                    return Loaded {
                        store: Self::default(),
                        warnings,
                    };
                }
                store.entries.truncate(MAX_RECENT);
                store.version = RECENT_VERSION;
                store
            }
            Err(error) => {
                warnings.push(invalid_json(path, "recent", &error));
                Self::default()
            }
        };
        Loaded { store, warnings }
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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedSession {
    pub id: String,
    pub user: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub auth: SavedAuth,
    #[serde(default)]
    pub accept_unknown_host_key: bool,
    #[serde(default)]
    pub ip: Option<String>,
    #[serde(default)]
    pub updated_at: u64,
}

fn default_port() -> u16 {
    22
}

impl SavedSession {
    pub fn matches(&self, host: &str, port: u16, user: &str) -> bool {
        self.port == port && self.host.eq_ignore_ascii_case(host.trim()) && self.user == user.trim()
    }

    pub fn is_key(&self) -> bool {
        matches!(self.auth, SavedAuth::Key { .. })
    }

    pub fn is_one_key(&self) -> bool {
        matches!(self.auth, SavedAuth::OneKey { .. })
    }

    pub fn key_path(&self) -> Option<&Path> {
        match &self.auth {
            SavedAuth::Key { path, .. } => Some(path),
            SavedAuth::Password { .. } | SavedAuth::OneKey { .. } => None,
        }
    }

    /// Whether an encrypted password or passphrase is attached directly to
    /// this session. A OneKey secret lives in the reusable credential store.
    pub fn has_secret(&self) -> bool {
        match &self.auth {
            SavedAuth::Password { secret } => secret.is_some(),
            SavedAuth::Key { passphrase, .. } => passphrase.is_some(),
            SavedAuth::OneKey { .. } => false,
        }
    }

    /// Label shown in the session picker. `(ip)` follows the account when the
    /// peer address is known and differs from the configured host.
    pub fn display_label(&self) -> String {
        let mut text = format!("{}@{}", self.user, self.host);
        if self.port != 22 {
            text.push(':');
            text.push_str(&self.port.to_string());
        }
        if let Some(ip) = self
            .ip
            .as_deref()
            .filter(|ip| !ip.is_empty() && !self.host.eq_ignore_ascii_case(ip))
        {
            text.push_str(" (");
            text.push_str(ip);
            text.push(')');
        }
        text
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedOneKey {
    pub id: String,
    pub label: String,
    pub user: String,
    /// [`cob_secret::Ciphertext`]. OneKeys are only created with a password,
    /// so a missing secret marks a damaged or unavailable profile.
    #[serde(default)]
    pub secret: Option<cob_secret::Ciphertext>,
    #[serde(default)]
    pub updated_at: u64,
}

impl SavedOneKey {
    pub fn has_secret(&self) -> bool {
        self.secret.is_some()
    }
}

#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedAuth {
    Password {
        /// [`cob_secret::Ciphertext`]. `None` means no password was saved yet.
        #[serde(default)]
        secret: Option<cob_secret::Ciphertext>,
    },
    Key {
        path: PathBuf,
        /// [`cob_secret::Ciphertext`] for the key passphrase.
        #[serde(default)]
        passphrase: Option<cob_secret::Ciphertext>,
    },
    /// The reusable account and password are owned by `SavedOneKey`.
    OneKey { key_id: String },
}

impl SavedAuth {
    pub fn password() -> Self {
        Self::Password { secret: None }
    }

    pub fn key(path: PathBuf) -> Self {
        Self::Key {
            path,
            passphrase: None,
        }
    }

    pub fn one_key(key_id: impl Into<String>) -> Self {
        Self::OneKey {
            key_id: key_id.into(),
        }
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

impl fmt::Debug for SavedAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password { secret } => f
                .debug_struct("Password")
                .field("secret", &secret.as_ref().map(|_| "***"))
                .finish(),
            Self::Key { path, passphrase } => f
                .debug_struct("Key")
                .field("path", path)
                .field("passphrase", &passphrase.as_ref().map(|_| "***"))
                .finish(),
            Self::OneKey { key_id } => f.debug_struct("OneKey").field("key_id", key_id).finish(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum StoreError {
    MissingSession,
    MissingOneKey,
    /// A profile needs a non-empty host and user and a non-zero port.
    InvalidProfile,
    /// A OneKey needs a non-empty label, user and password.
    InvalidOneKey,
    Secret(SecretError),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSession => f.write_str("saved SSH session not found"),
            Self::MissingOneKey => f.write_str("saved OneKey not found"),
            Self::InvalidProfile => {
                f.write_str("saved SSH session needs a host, a user and a port")
            }
            Self::InvalidOneKey => f.write_str("a OneKey needs a label, a user and a password"),
            Self::Secret(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<SecretError> for StoreError {
    fn from(error: SecretError) -> Self {
        Self::Secret(error)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedSessions {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    sessions: Vec<SavedSession>,
    #[serde(default)]
    one_keys: Vec<SavedOneKey>,
    #[serde(default = "default_next_id")]
    next_id: u64,
    #[serde(default = "default_next_id")]
    next_one_key_id: u64,
}

fn default_next_id() -> u64 {
    1
}

impl Default for SavedSessions {
    fn default() -> Self {
        Self {
            version: SESSIONS_VERSION,
            sessions: Vec::new(),
            one_keys: Vec::new(),
            next_id: 1,
            next_one_key_id: 1,
        }
    }
}

impl SavedSessions {
    pub fn sessions(&self) -> &[SavedSession] {
        &self.sessions
    }

    pub fn one_keys(&self) -> &[SavedOneKey] {
        &self.one_keys
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.one_keys.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&SavedSession> {
        self.sessions.iter().find(|session| session.id == id)
    }

    pub fn one_key(&self, id: &str) -> Option<&SavedOneKey> {
        self.one_keys.iter().find(|key| key.id == id)
    }

    pub fn find(&self, host: &str, port: u16, user: &str) -> Option<&SavedSession> {
        self.sessions
            .iter()
            .find(|session| session.matches(host, port, user))
    }

    /// Insert or update the profile for `user@host:port`, preserving an already
    /// saved secret unless the authentication method changed.
    pub fn upsert(
        &mut self,
        host: &str,
        port: u16,
        user: &str,
        accept_unknown_host_key: bool,
        ip: Option<&str>,
        auth: SavedAuth,
    ) -> Result<String, StoreError> {
        let host = host.trim();
        let user = user.trim();
        if host.is_empty() || user.is_empty() || port == 0 {
            return Err(StoreError::InvalidProfile);
        }
        if let Some(existing) = self
            .sessions
            .iter_mut()
            .find(|session| session.matches(host, port, user))
        {
            match (&mut existing.auth, auth) {
                (SavedAuth::Password { secret }, SavedAuth::Password { secret: incoming }) => {
                    // Keep the stored password unless the caller supplied a new
                    // one; `remember` passes an empty secret for "unchanged".
                    if incoming.is_some() {
                        *secret = incoming;
                    }
                }
                (
                    SavedAuth::Key { path, passphrase },
                    SavedAuth::Key {
                        path: incoming_path,
                        passphrase: incoming,
                    },
                ) => {
                    if *path != incoming_path {
                        // A different key file cannot reuse the old passphrase.
                        *path = incoming_path;
                        *passphrase = incoming;
                    } else if incoming.is_some() {
                        *passphrase = incoming;
                    }
                }
                (slot, incoming) => *slot = incoming,
            }
            existing.host = host.to_string();
            existing.user = user.to_string();
            existing.accept_unknown_host_key = accept_unknown_host_key;
            if let Some(ip) = ip {
                existing.ip = Some(ip.to_string());
            }
            existing.updated_at = now_secs();
            return Ok(existing.id.clone());
        }

        let id = format!("s{}", self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.sessions.push(SavedSession {
            id: id.clone(),
            user: user.to_string(),
            host: host.to_string(),
            port,
            auth,
            accept_unknown_host_key,
            ip: ip.map(str::to_string),
            updated_at: now_secs(),
        });
        Ok(id)
    }

    /// Encrypt and attach a password or key passphrase to a saved profile.
    pub fn set_secret(&mut self, id: &str, plaintext: &str) -> Result<(), StoreError> {
        if plaintext.is_empty() {
            return self.clear_secret(id);
        }
        let encrypted = cob_secret::protect(plaintext)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or(StoreError::MissingSession)?;
        match &mut session.auth {
            SavedAuth::Password { secret } => *secret = Some(encrypted),
            SavedAuth::Key { passphrase, .. } => *passphrase = Some(encrypted),
            SavedAuth::OneKey { .. } => return Ok(()),
        }
        session.updated_at = now_secs();
        Ok(())
    }

    pub fn clear_secret(&mut self, id: &str) -> Result<(), StoreError> {
        let session = self
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or(StoreError::MissingSession)?;
        match &mut session.auth {
            SavedAuth::Password { secret } => *secret = None,
            SavedAuth::Key { passphrase, .. } => *passphrase = None,
            SavedAuth::OneKey { .. } => {}
        }
        Ok(())
    }

    /// Decrypt the password or passphrase attached to a profile.
    pub fn secret(&self, id: &str) -> Result<Option<String>, StoreError> {
        let session = self.get(id).ok_or(StoreError::MissingSession)?;
        let encrypted = match &session.auth {
            SavedAuth::Password { secret } => secret.as_ref(),
            SavedAuth::Key { passphrase, .. } => passphrase.as_ref(),
            SavedAuth::OneKey { .. } => None,
        };
        match encrypted {
            Some(value) => Ok(Some(cob_secret::unprotect(value)?)),
            None => Ok(None),
        }
    }

    /// Decrypt the secret for `user@host:port`, if one is stored.
    pub fn secret_for(
        &self,
        host: &str,
        port: u16,
        user: &str,
    ) -> Result<Option<String>, StoreError> {
        match self.find(host, port, user) {
            Some(session) => self.secret(&session.id),
            None => Ok(None),
        }
    }

    /// Save a reusable account/password pair. Reusing the same label updates
    /// that OneKey instead of creating an indistinguishable duplicate.
    pub fn save_one_key(
        &mut self,
        label: &str,
        user: &str,
        plaintext: &str,
    ) -> Result<String, StoreError> {
        let label = label.trim();
        let user = user.trim();
        if label.is_empty() || user.is_empty() || plaintext.is_empty() {
            return Err(StoreError::InvalidOneKey);
        }
        let encrypted = cob_secret::protect(plaintext)?;
        let label_key = one_key_label_key(label);
        if let Some(key) = self
            .one_keys
            .iter_mut()
            .find(|key| one_key_label_key(&key.label) == label_key)
        {
            let id = key.id.clone();
            key.label = label.to_string();
            key.user = user.to_string();
            key.secret = Some(encrypted);
            key.updated_at = now_secs();
            // Saved hosts display and reconnect with the account owned by the
            // OneKey, so keep their denormalized user label in sync.
            for session in self.sessions.iter_mut().filter(|session| {
                matches!(
                    &session.auth,
                    SavedAuth::OneKey { key_id } if key_id == &id
                )
            }) {
                session.user = user.to_string();
                session.updated_at = now_secs();
            }
            return Ok(id);
        }

        let id = format!("k{}", self.next_one_key_id);
        self.next_one_key_id = self.next_one_key_id.saturating_add(1);
        self.one_keys.push(SavedOneKey {
            id: id.clone(),
            label: label.to_string(),
            user: user.to_string(),
            secret: Some(encrypted),
            updated_at: now_secs(),
        });
        Ok(id)
    }

    pub fn one_key_secret(&self, id: &str) -> Result<Option<String>, StoreError> {
        let key = self.one_key(id).ok_or(StoreError::MissingOneKey)?;
        key.secret
            .as_ref()
            .map(cob_secret::unprotect)
            .transpose()
            .map_err(StoreError::from)
    }

    /// Refresh (or clear, with `None`) the peer address of an existing profile.
    pub fn set_ip(&mut self, id: &str, ip: Option<&str>) -> bool {
        let Some(session) = self.sessions.iter_mut().find(|session| session.id == id) else {
            return false;
        };
        let next = ip.filter(|ip| !ip.is_empty()).map(str::to_string);
        if session.ip == next {
            return false;
        }
        session.ip = next;
        session.updated_at = now_secs();
        true
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let Some(index) = self.sessions.iter().position(|session| session.id == id) else {
            return false;
        };
        self.sessions.remove(index);
        true
    }

    /// Load saved profiles and report any recovery. See [`RecentStore::load`].
    pub fn load(path: &Path) -> Loaded<Self> {
        let (bytes, mut warnings) = read_bytes(path, "SSH session");
        let Some(bytes) = bytes else {
            return Loaded {
                store: Self::default(),
                warnings,
            };
        };
        let store = match serde_json::from_slice::<Self>(&bytes) {
            Ok(mut store) => {
                if store.version > SESSIONS_VERSION {
                    warnings.push(broken_warning(
                        path,
                        "SSH session",
                        &format!(
                            "version {} is newer than this build's {SESSIONS_VERSION}",
                            store.version
                        ),
                    ));
                    return Loaded {
                        store: Self::default(),
                        warnings,
                    };
                }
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
                store
            }
            Err(error) => {
                warnings.push(invalid_json(path, "SSH session", &error));
                Self::default()
            }
        };
        Loaded { store, warnings }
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

fn one_key_label_key(label: &str) -> String {
    label.trim().to_lowercase()
}

fn same_path(left: &Path, right: &Path) -> bool {
    normalize_path_key(left) == normalize_path_key(right)
}

/// Compare two local paths lexically.
///
/// Separators, trailing separators, `.` and `..` are normalized without
/// touching the filesystem (a recent entry may name a folder that no longer
/// exists). Case is folded only on Windows, where the filesystem is normally
/// case-insensitive; a POSIX path may legitimately contain `A` and `a`.
fn normalize_path_key(path: &Path) -> String {
    use std::path::Component;

    let fold = |text: String| {
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    };
    let mut prefix = String::new();
    let mut rooted = false;
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix_component) => {
                prefix = fold(prefix_component.as_os_str().to_string_lossy().into_owned());
            }
            Component::RootDir => rooted = true,
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.last().is_some_and(|part| part != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..".to_string());
                }
                // `..` at a root is clamped, like `/..` in POSIX.
            }
            Component::Normal(name) => parts.push(fold(name.to_string_lossy().into_owned())),
        }
    }
    let mut key = prefix;
    if rooted {
        key.push('/');
    }
    key.push_str(&parts.join("/"));
    key
}

fn same_remote_path(left: &str, right: &str) -> bool {
    left.trim_end_matches('/') == right.trim_end_matches('/')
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

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Build a ciphertext the way loading `ssh-sessions.json` does.
    fn stored(value: &str) -> cob_secret::Ciphertext {
        serde_json::from_str(&serde_json::to_string(value).unwrap()).unwrap()
    }

    fn temp_dir(name: &str) -> PathBuf {
        let unique = format!(
            "cob-connections-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn recent_store_keeps_ten_and_dedupes() {
        let mut store = RecentStore::default();
        let mut dirs = Vec::new();
        for index in 0..12 {
            let dir = temp_dir(&format!("recent-{index}"));
            store.record_local(dir.clone());
            dirs.push(dir);
        }
        assert_eq!(store.entries().len(), MAX_RECENT);
        let first = store.entries()[0].display();
        let last = store.entries().last().unwrap().display();
        assert!(!store.record_local(PathBuf::from(&first)));
        assert!(store.record_local(PathBuf::from(&last)));
        assert_eq!(store.entries()[0].display(), last);
        assert_eq!(store.entries().len(), MAX_RECENT);
        assert_eq!(
            store
                .entries()
                .iter()
                .filter(|entry| entry.display() == first)
                .count(),
            1
        );
        for dir in dirs {
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn visits_are_stamped_even_when_the_host_order_does_not_change() {
        let mut store: RecentStore =
            serde_json::from_str(r#"{"entries":[{"kind":"local","root":"one"}]}"#).unwrap();
        assert_eq!(store.entries()[0].opened_at_ms(), 0);
        store.touch_front(41);
        store.record_ssh("dev", "example.com", 22, "/srv", None);
        store.touch_front(42);
        let previous = store.entries()[0].clone();
        assert!(!store.record_ssh("dev", "example.com", 22, "/srv", None));
        store.touch_front(43);
        let reloaded: RecentStore =
            serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
        assert_eq!(reloaded.entries()[0].opened_at_ms(), 43);
        assert_eq!(reloaded.entries()[1].opened_at_ms(), 41);
        assert!(store.forget(&previous));
        assert_eq!(store.entries().len(), 1);
    }

    #[test]
    fn a_recent_entry_can_be_forgotten() {
        let mut store = RecentStore::default();
        store.record_local(PathBuf::from("/work/one"));
        store.record_local(PathBuf::from("/work/two"));
        let dead = RecentEntry::Local {
            opened_at_ms: 0,
            root: PathBuf::from("/work/one"),
        };
        assert!(store.forget(&dead));
        assert_eq!(store.entries().len(), 1);
        assert_eq!(store.entries()[0].display(), "/work/two");
        assert!(!store.forget(&dead));
    }

    #[test]
    fn recent_ssh_entry_updates_ip_and_path() {
        let mut store = RecentStore::default();
        assert!(store.record_ssh("dev", "example.com", 22, "/srv/app", None));
        assert!(!store.record_ssh("dev", "example.com", 22, "/srv/app", None));
        assert!(store.record_ssh("dev", "example.com", 22, "/srv/app", Some("10.0.0.4")));
        assert_eq!(store.entries().len(), 1);
        assert_eq!(
            store.entries()[0].display(),
            "dev@example.com:/srv/app (10.0.0.4)"
        );
        // A later failed lookup must keep the last known address.
        assert!(!store.record_ssh("dev", "example.com", 22, "/srv/app", None));
        assert_eq!(
            store.entries()[0].display(),
            "dev@example.com:/srv/app (10.0.0.4)"
        );
        assert!(store.record_ssh("dev", "example.com", 22, "/srv/other", Some("10.0.0.4")));
        assert_eq!(store.entries().len(), 2);
    }

    #[test]
    fn ssh_display_keeps_same_host_apart() {
        let entry = RecentEntry::Ssh {
            opened_at_ms: 0,
            user: "root".into(),
            host: "build".into(),
            port: 22,
            path: "/data".into(),
            ip: Some("192.168.1.20".into()),
        };
        assert_eq!(entry.display(), "root@build:/data (192.168.1.20)");

        let direct = RecentEntry::Ssh {
            opened_at_ms: 0,
            user: "root".into(),
            host: "192.168.1.20".into(),
            port: 22,
            path: "/data".into(),
            ip: Some("192.168.1.20".into()),
        };
        assert_eq!(direct.display(), "root@192.168.1.20:/data");
    }

    #[test]
    fn recent_save_and_load_round_trip() {
        let dir = temp_dir("recent-save");
        let path = dir.join("recents.json");
        let mut store = RecentStore::default();
        store.record_local(dir.join("project"));
        store.record_ssh("dev", "example.com", 2222, "/work", Some("10.1.2.3"));
        store.save(&path).unwrap();

        let loaded = RecentStore::load_or_default(&path);
        assert_eq!(loaded.entries(), store.entries());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn removing_a_saved_session_keeps_the_others() {
        let dir = temp_dir("remove-session");
        let path = dir.join("ssh-sessions.json");
        let mut store = SavedSessions::default();
        let keep = store
            .upsert(
                "keep.example",
                22,
                "dev",
                false,
                None,
                SavedAuth::password(),
            )
            .unwrap();
        let drop = store
            .upsert(
                "drop.example",
                22,
                "dev",
                false,
                None,
                SavedAuth::password(),
            )
            .unwrap();

        assert!(store.remove(&drop));
        assert!(!store.remove(&drop));
        store.save(&path).unwrap();

        let loaded = SavedSessions::load_or_default(&path);
        assert!(loaded.get(&drop).is_none());
        assert!(loaded.get(&keep).is_some());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_exhausted_id_counter_does_not_panic() {
        let mut store = SavedSessions::default();
        store.next_id = u64::MAX;
        let id = store
            .upsert(
                "host",
                22,
                "user",
                true,
                None,
                SavedAuth::Password { secret: None },
            )
            .unwrap();
        assert_eq!(id, format!("s{}", u64::MAX));
    }

    #[test]
    fn saved_auth_debug_redacts_ciphertext() {
        let auth = SavedAuth::Password {
            secret: Some(stored("dpapi:v1:deadbeef")),
        };
        let debug = format!("{auth:?}");
        assert!(debug.contains("***"));
        assert!(!debug.contains("deadbeef"));

        let auth = SavedAuth::Key {
            path: PathBuf::from("C:\\keys\\id_ed25519"),
            passphrase: Some(stored("dpapi:v1:cafe")),
        };
        let debug = format!("{auth:?}");
        assert!(debug.contains("***"));
        assert!(!debug.contains("cafe"));
    }

    #[test]
    fn ciphertext_newtype_keeps_the_stored_json_shape() {
        // `ssh-sessions.json` written by older builds must keep loading.
        let auth = SavedAuth::Password {
            secret: Some(stored("dpapi:v1:deadbeef")),
        };
        let json = serde_json::to_value(&auth).unwrap();
        assert_eq!(json["kind"], "password");
        assert_eq!(json["secret"], "dpapi:v1:deadbeef");
    }

    #[test]
    fn session_label_includes_ip_only_when_useful() {
        let mut session = SavedSession {
            id: "s1".into(),
            user: "dev".into(),
            host: "example.com".into(),
            port: 22,
            auth: SavedAuth::password(),
            accept_unknown_host_key: false,
            ip: Some("10.0.0.9".into()),
            updated_at: 0,
        };
        assert_eq!(session.display_label(), "dev@example.com (10.0.0.9)");
        session.ip = None;
        assert_eq!(session.display_label(), "dev@example.com");
        session.port = 2200;
        assert_eq!(session.display_label(), "dev@example.com:2200");
    }

    #[test]
    fn one_key_auth_round_trips_without_copying_the_secret() {
        let json = serde_json::to_value(SavedAuth::one_key("k1")).unwrap();
        assert_eq!(json["kind"], "one_key");
        assert_eq!(json["key_id"], "k1");
        let restored: SavedAuth = serde_json::from_value(json).unwrap();
        assert!(matches!(restored, SavedAuth::OneKey { ref key_id } if key_id == "k1"));

        let mut store = SavedSessions::default();
        let id = store
            .upsert("host", 22, "user", false, None, SavedAuth::one_key("k1"))
            .unwrap();
        let session = store.get(&id).unwrap();
        assert!(session.is_one_key());
        assert!(!session.is_key());
        assert!(!session.has_secret());
        assert!(store.secret(&id).unwrap().is_none());
    }

    #[test]
    fn legacy_agent_auth_migrates_without_losing_the_session() {
        let auth: SavedAuth = serde_json::from_value(serde_json::json!({
            "kind": "agent"
        }))
        .unwrap();
        assert!(matches!(auth, SavedAuth::Password { secret: None }));

        let store: SavedSessions = serde_json::from_value(serde_json::json!({
            "version": 1,
            "sessions": [{
                "id": "s1",
                "user": "dev",
                "host": "example.com",
                "port": 22,
                "auth": { "kind": "agent" },
                "updated_at": 1
            }],
            "next_id": 2
        }))
        .unwrap();
        assert!(store.one_keys().is_empty());
        assert!(matches!(
            &store.sessions()[0].auth,
            SavedAuth::Password { secret: None }
        ));
    }

    #[cfg(windows)]
    #[test]
    fn one_key_is_encrypted_and_reuses_its_label() {
        let dir = temp_dir("one-key");
        let path = dir.join("ssh-sessions.json");
        let mut store = SavedSessions::default();
        let id = store
            .save_one_key("Production", "deploy", "hunter2")
            .unwrap();
        assert_eq!(store.one_key(&id).unwrap().user, "deploy");
        let session_id = store
            .upsert(
                "example.com",
                22,
                "deploy",
                true,
                None,
                SavedAuth::one_key(&id),
            )
            .unwrap();
        assert_eq!(
            store.one_key_secret(&id).unwrap().as_deref(),
            Some("hunter2")
        );

        let updated = store
            .save_one_key("production", "release", "new-secret")
            .unwrap();
        assert_eq!(updated, id);
        assert_eq!(store.one_keys().len(), 1);
        assert_eq!(store.one_key(&id).unwrap().user, "release");
        assert_eq!(store.get(&session_id).unwrap().user, "release");
        assert_eq!(
            store.one_key_secret(&id).unwrap().as_deref(),
            Some("new-secret")
        );

        store.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("new-secret"));
        assert!(text.contains("dpapi:v1:"));

        let loaded = SavedSessions::load_or_default(&path);
        assert_eq!(loaded.one_key(&id).unwrap().label, "production");
        assert_eq!(
            loaded.one_key_secret(&id).unwrap().as_deref(),
            Some("new-secret")
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn auth_change_drops_the_old_secret() {
        let mut store = SavedSessions::default();
        let id = store
            .upsert(
                "example.com",
                22,
                "dev",
                false,
                None,
                SavedAuth::Password {
                    secret: Some(stored("old-ciphertext")),
                },
            )
            .unwrap();
        store
            .upsert(
                "example.com",
                22,
                "dev",
                true,
                Some("10.0.0.2"),
                SavedAuth::key(PathBuf::from("id_ed25519")),
            )
            .unwrap();
        let session = store.get(&id).unwrap();
        assert!(session.is_key());
        assert!(!session.has_secret());
    }

    #[test]
    fn upsert_refuses_a_profile_without_host_user_or_port() {
        let mut store = SavedSessions::default();
        for (host, port, user) in [("", 22, "dev"), ("host", 0, "dev"), ("host", 22, "  ")] {
            assert!(matches!(
                store.upsert(host, port, user, false, None, SavedAuth::password()),
                Err(StoreError::InvalidProfile)
            ));
        }
        assert!(store.is_empty());
    }

    #[test]
    fn a_newly_supplied_secret_replaces_the_stored_one() {
        let mut store = SavedSessions::default();
        let id = store
            .upsert(
                "host",
                22,
                "dev",
                false,
                None,
                SavedAuth::Password {
                    secret: Some(stored("old")),
                },
            )
            .unwrap();
        // An incoming `None` means "keep what is stored"...
        store
            .upsert(
                "host",
                22,
                "dev",
                false,
                None,
                SavedAuth::Password { secret: None },
            )
            .unwrap();
        assert_eq!(secret_field(&store, &id), "old");
        // ...while a supplied secret is a deliberate replacement.
        store
            .upsert(
                "host",
                22,
                "dev",
                false,
                None,
                SavedAuth::Password {
                    secret: Some(stored("new")),
                },
            )
            .unwrap();
        assert_eq!(secret_field(&store, &id), "new");
    }

    fn secret_field(store: &SavedSessions, id: &str) -> String {
        let value = serde_json::to_value(&store.get(id).unwrap().auth).unwrap();
        value["secret"].as_str().unwrap().to_string()
    }

    #[test]
    fn a_newer_store_version_is_backed_up_instead_of_downgraded() {
        let dir = temp_dir("newer-sessions");
        let path = dir.join("ssh-sessions.json");
        fs::write(
            &path,
            r#"{"version":99,"sessions":[{"id":"s1","user":"dev","host":"future","port":22,"auth":{"kind":"agent"},"updated_at":1}],"next_id":2}"#,
        )
        .unwrap();

        let loaded = SavedSessions::load(&path);
        assert!(loaded.store.is_empty());
        assert!(loaded.has_warnings());
        assert!(!path.exists(), "the newer file must not be overwritten");
        let backup = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .any(|entry| entry.file_name().to_string_lossy().contains(".broken-"));
        assert!(backup, "the newer file should be preserved as a backup");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn password_is_encrypted_at_rest_and_can_be_reloaded() {
        let dir = temp_dir("session-save");
        let path = dir.join("ssh-sessions.json");
        let mut store = SavedSessions::default();
        let id = store
            .upsert(
                "example.com",
                22,
                "dev",
                false,
                Some("10.0.0.8"),
                SavedAuth::password(),
            )
            .unwrap();
        store.set_secret(&id, "hunter2").unwrap();
        store.save(&path).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("hunter2"));
        assert!(text.contains("dpapi:v1:"));

        let mut loaded = SavedSessions::load_or_default(&path);
        let session = loaded.find("example.com", 22, "dev").unwrap();
        assert_eq!(session.display_label(), "dev@example.com (10.0.0.8)");
        assert_eq!(loaded.secret(&id).unwrap().as_deref(), Some("hunter2"));
        assert_eq!(
            loaded
                .secret_for("example.com", 22, "dev")
                .unwrap()
                .as_deref(),
            Some("hunter2")
        );

        loaded.clear_secret(&id).unwrap();
        assert!(!loaded.get(&id).unwrap().has_secret());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_session_data_is_preserved_without_echoing_payloads_in_warnings() {
        let dir = temp_dir("session-warning");
        let path = dir.join("ssh-sessions.json");
        let bad = br#"{"version":2,"sessions":[{"id":"s1","port":"dpapi:v1:private-value"}]}"#;
        fs::write(&path, bad).unwrap();
        let loaded = SavedSessions::load(&path);
        assert!(loaded.store.is_empty());
        assert_eq!(loaded.warnings.len(), 1);
        let warning = &loaded.warnings[0];
        assert!(warning.message.contains("line"));
        assert!(!warning.message.contains("private-value"));
        assert!(!format!("{loaded:?}").contains("dpapi:"));
        assert_eq!(fs::read(warning.backup.as_ref().unwrap()).unwrap(), bad);

        fs::write(&path, [0xff, 0x00]).unwrap();
        let second = SavedSessions::load(&path);
        let backup = second.warnings[0].backup.as_ref().unwrap();
        assert_eq!(fs::read(backup).unwrap(), [0xff, 0x00]);
        assert_eq!(fs::read(warning.backup.as_ref().unwrap()).unwrap(), bad);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_store_is_backed_up() {
        let dir = temp_dir("corrupt");
        let path = dir.join("recents.json");
        fs::write(&path, "{not json").unwrap();
        let store = RecentStore::load_or_default(&path);
        assert!(store.is_empty());
        assert!(dir.read_dir().unwrap().flatten().any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains("recents.json.broken")
        }));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_store_load_reports_a_structured_warning() {
        let dir = temp_dir("corrupt-warning");
        let path = dir.join("recents.json");
        fs::write(&path, "{not json").unwrap();
        let loaded = RecentStore::load(&path);
        assert!(loaded.store.is_empty());
        assert_eq!(loaded.warnings.len(), 1);
        let warning = &loaded.warnings[0];
        assert_eq!(warning.path, path);
        assert!(
            warning
                .backup
                .as_ref()
                .is_some_and(|backup| backup.exists()),
            "the broken file must be preserved"
        );
        assert!(
            warning.message.contains("invalid"),
            "unexpected message: {}",
            warning.message
        );

        // A missing file is a first run, not a warning.
        let loaded = RecentStore::load(&dir.join("absent.json"));
        assert!(!loaded.has_warnings());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_valid_store_loads_without_warnings() {
        let dir = temp_dir("valid-warning");
        let path = dir.join("ssh-sessions.json");
        let mut store = SavedSessions::default();
        store
            .upsert("host", 22, "dev", false, None, SavedAuth::one_key("k1"))
            .unwrap();
        store.save(&path).unwrap();
        let loaded = SavedSessions::load(&path);
        assert!(loaded.warnings.is_empty());
        assert_eq!(loaded.store.sessions().len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn same_path_normalizes_lexically_without_touching_the_disk() {
        assert!(same_path(
            Path::new("/work/./project/"),
            Path::new("/work/project")
        ));
        assert!(same_path(
            Path::new("/work/a/../project"),
            Path::new("/work/project")
        ));
        assert!(!same_path(
            Path::new("/work/project"),
            Path::new("/work/project2")
        ));
        // A path that does not exist must still compare, not error out.
        assert!(same_path(
            Path::new("/does/not/exist/"),
            Path::new("/does/not/exist")
        ));
    }

    #[cfg(windows)]
    #[test]
    fn same_path_folds_case_and_separators_on_windows() {
        assert!(same_path(
            Path::new(r"C:\Work\Project\"),
            Path::new("c:/work/project")
        ));
        assert!(!same_path(Path::new(r"C:\Work"), Path::new(r"D:\Work")));
    }

    #[cfg(not(windows))]
    #[test]
    fn same_path_stays_case_sensitive_on_posix() {
        assert!(!same_path(
            Path::new("/work/Project"),
            Path::new("/work/project")
        ));
    }
}
