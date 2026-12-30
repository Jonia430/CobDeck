//! Host order and selection for the last active window. SSH credentials stay
//! in the separate connection store.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// An SSH account, independent of its current connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HostRef {
    pub(crate) user: String,
    pub(crate) host: String,
    pub(crate) port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum HostIdentity {
    Local,
    Ssh(HostRef),
}

impl HostIdentity {
    pub(crate) fn new(user: impl Into<String>, host: impl Into<String>, port: u16) -> Self {
        Self::Ssh(HostRef {
            user: user.into(),
            host: host.into(),
            port,
        })
    }

    pub(crate) fn id(&self) -> String {
        match self {
            Self::Local => "local".into(),
            Self::Ssh(h) => format!("{}@{}:{}", h.user, h.host.to_ascii_lowercase(), h.port),
        }
    }

    pub(crate) fn ssh(&self) -> Option<&HostRef> {
        match self {
            Self::Local => None,
            Self::Ssh(h) => Some(h),
        }
    }
}

/// The last active window. A v1 file without `hosts` restores the single host
/// named by `user`/`host`/`port`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum LastSession {
    Window {
        active: HostIdentity,
        hosts: Vec<HostIdentity>,
    },
    // Pre-unification formats.
    Local,
    Remote {
        user: String,
        host: String,
        port: u16,
        /// Every host the window had, the active one included. Empty for a
        /// single-host window.
        #[serde(default)]
        hosts: Vec<HostRef>,
    },
}

impl LastSession {
    pub(crate) fn into_hosts(self) -> (HostIdentity, Vec<HostIdentity>) {
        match self {
            Self::Window { active, hosts } => (active, hosts),
            Self::Local => (HostIdentity::Local, vec![HostIdentity::Local]),
            Self::Remote {
                user,
                host,
                port,
                hosts,
            } => {
                let active = HostIdentity::new(user, host, port);
                let mut order = vec![HostIdentity::Local];
                order.extend(hosts.into_iter().map(HostIdentity::Ssh));
                if !order.contains(&active) {
                    order.push(active.clone());
                }
                (active, order)
            }
        }
    }
}

/// Read the recorded mode. A missing or unreadable file means "local".
pub(crate) fn load(path: &Path) -> Option<LastSession> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Record the mode atomically. A failed write only costs the next launch its
/// remembered mode, so it is logged and never surfaced.
pub(crate) fn save(path: &Path, session: &LastSession) {
    let Ok(text) = serde_json::to_vec_pretty(session) else {
        return;
    };
    if let Err(error) = cob_persist::write_atomic(path, &text) {
        log::warn!("1.0 last session: write failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cobdeck-last-session-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("last-session.json")
    }

    #[test]
    fn local_and_remote_sessions_roundtrip() {
        let path = temp_path("roundtrip");
        save(&path, &LastSession::Local);
        assert_eq!(load(&path), Some(LastSession::Local));

        let remote = LastSession::Remote {
            user: "deploy".into(),
            host: "10.0.0.24".into(),
            port: 2222,
            hosts: vec![
                HostRef {
                    user: "deploy".into(),
                    host: "10.0.0.24".into(),
                    port: 2222,
                },
                HostRef {
                    user: "root".into(),
                    host: "build.example".into(),
                    port: 22,
                },
            ],
        };
        save(&path, &remote);
        assert_eq!(load(&path), Some(remote));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn mixed_order_survives_with_either_active_host() {
        let path = temp_path("mixed");
        let hosts = vec![HostIdentity::new("alice", "dev", 2222), HostIdentity::Local];
        for active in &hosts {
            save(
                &path,
                &LastSession::Window {
                    active: active.clone(),
                    hosts: hosts.clone(),
                },
            );
            assert_eq!(
                load(&path).unwrap().into_hosts(),
                (active.clone(), hosts.clone())
            );
        }
        let legacy = LastSession::Remote {
            user: "alice".into(),
            host: "dev".into(),
            port: 2222,
            hosts: vec![],
        };
        assert_eq!(
            legacy.into_hosts(),
            (
                hosts[0].clone(),
                vec![HostIdentity::Local, hosts[0].clone()]
            )
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_missing_or_broken_file_falls_back_to_local() {
        let path = temp_path("broken");
        let _ = std::fs::remove_file(&path);
        assert_eq!(load(&path), None);

        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(load(&path), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// An older single-host file has no `hosts` list; it still identifies the
    /// host and restores with an empty registry.
    #[test]
    fn a_file_without_hosts_restores_its_single_host() {
        let dir =
            std::env::temp_dir().join(format!("cobdeck-last-session-{}-hosts", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("last-session.json");
        std::fs::write(
            &path,
            br#"{"kind":"remote","user":"dev","host":"box","port":22}"#,
        )
        .unwrap();
        assert_eq!(
            load(&path),
            Some(LastSession::Remote {
                user: "dev".into(),
                host: "box".into(),
                port: 22,
                hosts: Vec::new(),
            })
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
