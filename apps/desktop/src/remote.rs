//! Authenticate SSH independently of the optional workspace Server.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::i18n::tr;
use cob_secret::SecretString;
use cob_ssh::{SshAuth, SshConfig, SshConnection, SshControl};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// How long the form waits for a TCP/SSH handshake before reporting a
/// timeout. Authentication and channel setup are bounded inside `cob-ssh`.
pub(crate) const SSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Default grid in the SSH configuration. Control connections allocate no PTY.
pub(crate) const DEFAULT_COLS: u16 = 120;
pub(crate) const DEFAULT_ROWS: u16 = 32;
pub(crate) const SCROLLBACK: usize = 10_000;
/// Reconnecting a saved layout can request several panes at once. Some sshd
/// and PAM configurations reject concurrent password authentications for the
/// same account, so queue handshakes per account. Established sessions do not
/// retain the slot.
const MAX_CONCURRENT_SSH_HANDSHAKES_PER_HOST: usize = 1;

static SSH_HANDSHAKE_GATES: OnceLock<Mutex<HashMap<String, Arc<Semaphore>>>> = OnceLock::new();

/// Bound concurrent SSH handshakes for one account. The permit covers TCP,
/// key exchange and authentication only; established sessions do not hold it.
pub(crate) async fn acquire_ssh_handshake_slot(config: &SshConfig) -> OwnedSemaphorePermit {
    let gate = {
        let gates = SSH_HANDSHAKE_GATES.get_or_init(|| Mutex::new(HashMap::new()));
        let mut gates = gates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        gates
            .entry(config.label())
            .or_insert_with(|| Arc::new(Semaphore::new(MAX_CONCURRENT_SSH_HANDSHAKES_PER_HOST)))
            .clone()
    };
    gate.acquire_owned()
        .await
        .expect("the SSH handshake gate is never closed")
}

/// The values typed into the SSH form.
#[derive(Clone, Debug)]
pub(crate) enum SshFormAuth {
    Password { password: String },
    Key { path: PathBuf, passphrase: String },
    OneKey { password: String },
}

#[derive(Clone, Debug)]
pub(crate) struct SshFormData {
    pub host: String,
    pub port: String,
    pub user: String,
    pub auth: SshFormAuth,
    /// Trust an unknown host key and append it to known_hosts.
    pub trust_new: bool,
}

impl SshFormData {
    pub(crate) fn port_number(&self) -> u16 {
        self.port.trim().parse().unwrap_or(22)
    }

    pub(crate) fn trimmed_host(&self) -> &str {
        self.host.trim()
    }

    pub(crate) fn trimmed_user(&self) -> &str {
        self.user.trim()
    }
}

/// A live connection plus everything the remote window needs to open more
/// tabs on the same host.
pub(crate) struct RemoteStart {
    pub(crate) session: SshConnection,
    /// Resolved config (aliases expanded) used for every later tab.
    pub(crate) config: SshConfig,
    pub(crate) client: Option<std::sync::Arc<cob_server_client::Client>>,
    pub(crate) home: String,
}

/// Build the connection config from the form. The password lives in a
/// [`SecretString`] that wipes itself and never appears in `Debug`.
pub(crate) fn config_from_form(data: &SshFormData, fallback_known_hosts: PathBuf) -> SshConfig {
    SshConfig {
        host: data.trimmed_host().to_string(),
        port: data.port_number(),
        user: data.trimmed_user().to_string(),
        auth: match &data.auth {
            SshFormAuth::Password { password } | SshFormAuth::OneKey { password } => {
                SshAuth::Password(SecretString::new(password.clone()))
            }
            SshFormAuth::Key { path, passphrase } => SshAuth::Key {
                path: expand_home(path),
                passphrase: (!passphrase.is_empty()).then(|| SecretString::new(passphrase.clone())),
            },
        },
        cols: DEFAULT_COLS,
        rows: DEFAULT_ROWS,
        scrollback: SCROLLBACK,
        accept_unknown_host_key: data.trust_new,
        known_hosts_path: None,
        known_hosts_fallback_path: Some(fallback_known_hosts),
        // Keepalive still detects a dead link; a healthy idle session may
        // stay open indefinitely.
        inactivity_timeout: None,
        max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
        idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
    }
}

fn expand_home(path: &std::path::Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    path.to_path_buf()
}

/// Connect, then read the login directory before opening the window.
pub(crate) async fn connect(
    config: SshConfig,
    #[cfg(test)] fixture_home: Option<String>,
) -> Result<RemoteStart, String> {
    let session = {
        let _slot = acquire_ssh_handshake_slot(&config).await;
        tokio::time::timeout(
            SSH_CONNECT_TIMEOUT,
            cob_ssh::connect_control(config.clone()),
        )
        .await
        .map_err(|_| tr("SSH 连接超时").to_string())?
        .map_err(|error| {
            let stage = if error.is::<cob_ssh::AuthenticationFailed>() {
                tr("SSH 认证失败")
            } else {
                tr("SSH 连接失败")
            };
            format!("{stage}: {error:#}")
        })?
    };
    #[cfg(test)]
    if let Some(home) = fixture_home {
        return Ok(RemoteStart {
            session,
            config,
            home,
            client: None,
        });
    }
    // Only resolve the login directory here. Server deployment belongs to the
    // background workspace connection and must never gate an SSH login.
    let transport = cob_server_bootstrap::SshServerTransport::new(&session.control);
    let home = tokio::time::timeout(Duration::from_secs(6), transport.deployment_home())
        .await
        .map_err(|error| format!("{} (SSH pwd): {error}", tr("SSH 连接失败")))?
        .map_err(|error| format!("{} (SSH pwd): {error}", tr("SSH 连接失败")))?;
    if !home.starts_with('/') || home.contains('\0') {
        return Err(format!("Invalid SSH login directory: {home:?}"));
    }
    Ok(RemoteStart {
        client: None,
        session,
        config,
        home,
    })
}

/// Remote workspaces and panes share one authenticated Server client.
#[derive(Clone)]
pub(crate) struct RemoteWindow {
    pub(crate) user: String,
    pub(crate) host: String,
    pub(crate) port: u16,
    /// Absent while the background Server deployment is pending or unavailable.
    pub(crate) client: Option<std::sync::Arc<cob_server_client::Client>>,
    /// Serialize deployment across workspaces on this authenticated connection.
    pub(crate) server_connect: Arc<tokio::sync::Mutex<Option<Arc<cob_server_client::Client>>>>,
    pub(crate) home: String,
    /// Resolved connection config used for reconnects.
    pub(crate) config: SshConfig,
    pub(crate) control: SshControl,
}

impl From<RemoteStart> for RemoteWindow {
    fn from(start: RemoteStart) -> Self {
        Self {
            user: start.config.user.clone(),
            host: start.config.host.clone(),
            port: start.config.port,
            config: start.config,
            home: start.home,
            client: start.client,
            server_connect: Default::default(),
            control: start.session.control,
        }
    }
}

impl RemoteWindow {
    /// All workspaces sharing this login must reuse one successful deployment.
    pub(crate) async fn deploy_server(&self) -> anyhow::Result<Arc<cob_server_client::Client>> {
        let mut shared = self.server_connect.lock().await;
        if let Some(client) = shared.as_ref().filter(|client| !client.is_closed()) {
            return Ok(client.clone());
        }
        let client = crate::remote_server::connect_server_client(&self.control, &self.home).await?;
        *shared = Some(client.clone());
        Ok(client)
    }

    pub(crate) fn label(&self) -> String {
        if self.port == 22 {
            format!("{}@{}", self.user, self.host)
        } else {
            format!("{}@{}:{}", self.user, self.host, self.port)
        }
    }
}

/// Expand a leading `~` in a remote workspace path to the login directory.
/// Only a bare `~` and `~/...` are expanded; `~user`
/// is left to the server, as it would be in a shell.
pub(crate) fn expand_remote_tilde(raw: &str, home: &str) -> String {
    let raw = raw.trim();
    if raw == "~" {
        return home.to_string();
    }
    match raw.strip_prefix("~/") {
        Some(rest) if !home.is_empty() => {
            format!("{}/{}", home.trim_end_matches('/'), rest)
        }
        _ => raw.to_string(),
    }
}

/// Split what the user typed into the directory to list and the prefix the
/// suggestions must match. This is the VS Code/0.x behaviour: `~/src/co`
/// lists `~/src` and filters on `co`, while a trailing slash lists the whole
/// directory.
pub(crate) fn split_remote_query(query: &str, home: &str) -> Option<(String, String)> {
    let text = expand_remote_tilde(query, home);
    if !text.starts_with('/') {
        return None;
    }
    if text.ends_with('/') {
        let trimmed = text.trim_end_matches('/');
        let parent = if trimmed.is_empty() {
            "/".to_string()
        } else {
            trimmed.to_string()
        };
        return Some((parent, String::new()));
    }
    match text.rsplit_once('/') {
        Some(("", name)) => Some(("/".to_string(), name.to_string())),
        Some((parent, name)) => Some((parent.to_string(), name.to_string())),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ssh_login_does_not_require_a_server_or_start_deployment() {
        let server = cob_ssh::test_support::TestSshServer::start().await.unwrap();
        // The fixture supports the SSH home probe, but rejects every Server
        // deployment command and SFTP request. Login must still succeed.
        let start = connect(server.config.clone(), None).await.unwrap();
        assert_eq!(start.home, "/srv/work");
        assert!(start.client.is_none());
        assert!(start.session.control.is_connected_now());
        assert_eq!(
            server
                .channel_opens
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            server
                .shell_requests
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        start.session.control.shutdown().await;
    }

    fn form(auth: SshFormAuth) -> SshFormData {
        SshFormData {
            host: "example.com".to_string(),
            port: "2222".to_string(),
            user: "deploy".to_string(),
            auth,
            trust_new: false,
        }
    }

    #[test]
    fn private_key_auth_keeps_the_path_and_optional_passphrase() {
        let data = form(SshFormAuth::Key {
            path: PathBuf::from("C:\\keys\\id_ed25519"),
            passphrase: "secret".to_string(),
        });
        let config = config_from_form(&data, PathBuf::from("known_hosts"));

        assert_eq!(config.port, 2222);
        assert!(matches!(
            config.auth,
            SshAuth::Key {
                ref path,
                passphrase: Some(ref passphrase),
            } if path == std::path::Path::new("C:\\keys\\id_ed25519")
                && passphrase.as_str() == "secret"
        ));
    }

    #[test]
    fn a_remote_tilde_expands_to_the_login_directory() {
        assert_eq!(expand_remote_tilde("~", "/root"), "/root");
        assert_eq!(expand_remote_tilde("~/src", "/root"), "/root/src");
        assert_eq!(expand_remote_tilde("~/src", "/root/"), "/root/src");
        assert_eq!(expand_remote_tilde("~/src", "/"), "/src");
        assert_eq!(expand_remote_tilde("/srv/app", "/root"), "/srv/app");
        assert_eq!(expand_remote_tilde("~other/app", "/root"), "~other/app");
    }

    #[test]
    fn remote_suggestions_split_the_parent_from_the_prefix() {
        assert_eq!(
            split_remote_query("~/", "/root"),
            Some(("/root".to_string(), String::new()))
        );
        assert_eq!(
            split_remote_query("~/src/co", "/root"),
            Some(("/root/src".to_string(), "co".to_string()))
        );
        assert_eq!(
            split_remote_query("/srv/app/", "/root"),
            Some(("/srv/app".to_string(), String::new()))
        );
        assert_eq!(
            split_remote_query("/", "/root"),
            Some(("/".to_string(), String::new()))
        );
        assert_eq!(split_remote_query("src", "/root"), None);
    }

    #[test]
    fn one_key_resolves_to_password_auth_for_the_selected_account() {
        let data = form(SshFormAuth::OneKey {
            password: "secret".to_string(),
        });
        let config = config_from_form(&data, PathBuf::from("known_hosts"));

        assert_eq!(config.user, "deploy");
        assert!(matches!(
            config.auth,
            SshAuth::Password(ref password) if password.as_str() == "secret"
        ));
    }

    #[tokio::test]
    async fn host_handshakes_wait_for_the_previous_authentication() {
        let data = form(SshFormAuth::Password {
            password: "secret".to_string(),
        });
        let config = config_from_form(&data, PathBuf::from("known_hosts"));

        let first = acquire_ssh_handshake_slot(&config).await;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let waiting = {
            let config = config.clone();
            tokio::spawn(async move {
                let _ = started_tx.send(());
                acquire_ssh_handshake_slot(&config).await
            })
        };
        started_rx.await.expect("the queued handshake should start");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            !waiting.is_finished(),
            "a second handshake must wait for the previous authentication"
        );

        drop(first);
        let second = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("the queued handshake should acquire the released slot")
            .expect("the handshake gate task should not panic");
        drop(second);
    }
}
