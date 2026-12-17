//! Saved SSH profiles for the 1.0 shell.
//!
//! A successful password login is remembered so the startup restore can
//! reconnect without asking again. The password is stored through
//! [`cob_secret`] as ciphertext; on a platform without secure storage (only
//! Windows has DPAPI today) the profile is skipped and the next launch asks
//! for the password instead. Nothing here ever logs or echoes a secret.

use std::path::PathBuf;

use cob_connections::{SavedAuth, SavedOneKey, SavedSession, SavedSessions};
use cob_ssh::{SshAuth, SshConfig};

use crate::i18n::tr;
use crate::prefs;

/// A profile that can be replayed without user input.
pub(crate) enum SavedLoginAuth {
    Password(String),
    Key {
        path: PathBuf,
        passphrase: Option<String>,
    },
    OneKey {
        user: String,
        password: String,
    },
}

pub(crate) struct SavedLogin {
    pub(crate) user: String,
    pub(crate) auth: SavedLoginAuth,
    pub(crate) accept_unknown_host_key: bool,
}

/// Remember a successful password, private-key or OneKey login. The store is
/// re-read before the write so another window's entries survive.
pub(crate) fn remember(config: &SshConfig, ip: Option<&str>, auth_override: Option<SavedAuth>) {
    if !cob_secret::is_available() {
        return;
    }
    let auth = auth_override.unwrap_or_else(|| match &config.auth {
        SshAuth::Password(_) => SavedAuth::password(),
        SshAuth::Key { path, .. } => SavedAuth::key(path.clone()),
    });
    let uses_one_key = matches!(auth, SavedAuth::OneKey { .. });
    let secret = match &config.auth {
        SshAuth::Password(password) if !password.is_empty() => Some(password.as_str()),
        SshAuth::Key {
            passphrase: Some(passphrase),
            ..
        } if !passphrase.is_empty() => Some(passphrase.as_str()),
        _ => None,
    };
    let path = prefs::ssh_sessions_path();
    let mut store = SavedSessions::load_or_default(&path);
    let saved = match store.upsert(
        &config.host,
        config.port,
        &config.user,
        config.accept_unknown_host_key,
        ip,
        auth,
    ) {
        Ok(id) if !uses_one_key => match secret {
            Some(secret) => store.set_secret(&id, secret),
            None => Ok(()),
        },
        Ok(_) => Ok(()),
        Err(error) => Err(error),
    };
    match saved {
        Ok(()) => {
            if let Err(error) = store.save(&path) {
                log::warn!("1.0 connections: saving the SSH profile failed: {error}");
            }
        }
        Err(error) => log::warn!("1.0 connections: the SSH profile was not saved: {error}"),
    }
}

pub(crate) fn save_one_key(label: &str, user: &str, password: &str) -> Result<String, String> {
    if !cob_secret::is_available() {
        return Err(tr("当前平台没有可用的系统加密存储").to_string());
    }
    let path = prefs::ssh_sessions_path();
    let mut store = SavedSessions::load_or_default(&path);
    let id = store
        .save_one_key(label, user, password)
        .map_err(|error| error.to_string())?;
    store.save(&path).map_err(|error| error.to_string())?;
    Ok(id)
}

pub(crate) fn one_keys() -> Vec<SavedOneKey> {
    SavedSessions::load_or_default(&prefs::ssh_sessions_path())
        .one_keys()
        .to_vec()
}

/// Remove one saved SSH profile from the history picker. Shared OneKeys are
/// reusable credentials and stay untouched.
pub(crate) fn forget_saved_session(id: &str) -> Result<bool, String> {
    let path = prefs::ssh_sessions_path();
    let mut store = SavedSessions::load_or_default(&path);
    if !store.remove(id) {
        return Ok(false);
    }
    store.save(&path)?;
    Ok(true)
}

/// Profiles for the SSH picker, most recently used first.
pub(crate) fn saved_sessions() -> Vec<SavedSession> {
    let mut sessions = SavedSessions::load_or_default(&prefs::ssh_sessions_path())
        .sessions()
        .to_vec();
    sessions.sort_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| left.host.cmp(&right.host))
            .then_with(|| left.user.cmp(&right.user))
    });
    sessions
}

pub(crate) fn one_key_login(id: &str) -> Result<Option<(String, String)>, String> {
    let store = SavedSessions::load_or_default(&prefs::ssh_sessions_path());
    let Some(key) = store.one_key(id) else {
        return Ok(None);
    };
    Ok(store
        .one_key_secret(id)
        .map_err(|error| error.to_string())?
        .map(|password| (key.user.clone(), password)))
}

/// The resolved authentication and host-key policy for a saved host.
/// `Ok(None)` means no playable profile or a missing encrypted secret.
pub(crate) fn saved_login(user: &str, host: &str, port: u16) -> Result<Option<SavedLogin>, String> {
    let store = SavedSessions::load_or_default(&prefs::ssh_sessions_path());
    let Some(session) = store.find(host, port, user) else {
        return Ok(None);
    };
    let auth = match &session.auth {
        SavedAuth::Password { .. } => {
            let Some(password) = store
                .secret(&session.id)
                .map_err(|error| error.to_string())?
            else {
                return Ok(None);
            };
            SavedLoginAuth::Password(password)
        }
        SavedAuth::Key { path, .. } => SavedLoginAuth::Key {
            path: path.clone(),
            passphrase: store
                .secret(&session.id)
                .map_err(|error| error.to_string())?,
        },
        SavedAuth::OneKey { key_id } => {
            let Some(key) = store.one_key(key_id) else {
                return Ok(None);
            };
            let Some(password) = store
                .one_key_secret(key_id)
                .map_err(|error| error.to_string())?
            else {
                return Ok(None);
            };
            SavedLoginAuth::OneKey {
                user: key.user.clone(),
                password,
            }
        }
    };
    let user = match &auth {
        SavedLoginAuth::OneKey { user, .. } => user.clone(),
        _ => session.user.clone(),
    };
    Ok(Some(SavedLogin {
        user,
        auth,
        accept_unknown_host_key: session.accept_unknown_host_key,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without a platform secret store a profile must never be written in
    /// plaintext form; `saved_login` then reports no profile.
    #[test]
    fn a_platform_without_secret_storage_never_offers_a_saved_password() {
        if cob_secret::is_available() {
            return;
        }
        let host = format!("unavailable-secret-store-{}", std::process::id());
        let config = SshConfig {
            host: host.clone(),
            port: 22,
            user: "deploy".into(),
            auth: SshAuth::Password(cob_secret::SecretString::new("hunter2")),
            cols: 80,
            rows: 24,
            scrollback: 1000,
            accept_unknown_host_key: false,
            known_hosts_path: None,
            known_hosts_fallback_path: None,
            inactivity_timeout: None,
            max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
            idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
        };
        remember(&config, None, None);
        assert!(
            saved_login("deploy", &host, 22)
                .expect("no store is not an error")
                .is_none()
        );
    }
}
