//! SSH connection setup for the 1.0 shell.
//!
//! The form is chrome; this module owns the parts worth testing without a
//! window: turning the fields into an [`SshConfig`], connecting on the Tokio
//! runtime, and probing the login directory and shell that name the remote
//! window and decide where its first tab starts.

use std::path::PathBuf;
use std::time::Duration;

use crate::i18n::tr;
use cob_secret::SecretString;
use cob_ssh::{SshAuth, SshConfig, SshControl, SshSession};

/// How long the form waits for a TCP/SSH handshake before reporting a
/// timeout. Authentication and channel setup are bounded inside `cob-ssh`.
pub(crate) const SSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Initial grid until the first frame measures the pane. SSH needs a PTY size
/// at connect time; the measured grid replaces it immediately.
pub(crate) const DEFAULT_COLS: u16 = 120;
pub(crate) const DEFAULT_ROWS: u16 = 32;
pub(crate) const SCROLLBACK: usize = 10_000;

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
    pub(crate) session: SshSession,
    /// Resolved config (aliases expanded) used for every later tab.
    pub(crate) config: SshConfig,
    /// The login directory the shell reported.
    pub(crate) home: String,
    /// Basename of the login shell (`bash`, `zsh`, …) for the status bar.
    pub(crate) shell: String,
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

/// Connect, then read `pwd` and the login shell in parallel so the window
/// opens after one round trip instead of two.
pub(crate) async fn connect(config: SshConfig) -> Result<RemoteStart, String> {
    let session = tokio::time::timeout(
        SSH_CONNECT_TIMEOUT,
        cob_ssh::connect_session(config.clone()),
    )
    .await
    .map_err(|_| tr("SSH 连接超时").to_string())?
    .map_err(|error| format!("{error:#}"))?;
    let control = session.control.clone();
    let shell_control = control.clone();
    let (pwd, shell) = tokio::join!(
        tokio::time::timeout(
            Duration::from_secs(6),
            control.exec("pwd", Duration::from_secs(6), 4096),
        ),
        probe_remote_shell(&shell_control),
    );
    let pwd = match pwd {
        Ok(Ok(output)) => output.stdout_text().trim().to_string(),
        Ok(Err(error)) => return Err(format!("{error:#}")),
        Err(_) => return Err(tr("读取远程目录超时").to_string()),
    };
    if !pwd.starts_with('/') {
        return Err(tr("远程 pwd 没有返回绝对路径").to_string());
    }
    Ok(RemoteStart {
        session,
        config,
        home: pwd,
        shell,
    })
}

/// `printf '%s\n' "$SHELL"`, shortened to the binary name.
pub(crate) async fn probe_remote_shell(control: &SshControl) -> String {
    let output = control
        .exec("printf '%s\\n' \"$SHELL\"", Duration::from_secs(6), 4096)
        .await;
    let Ok(output) = output else {
        return "sh".to_string();
    };
    let path = output.stdout_text();
    let path = path.lines().map(str::trim).find(|line| !line.is_empty());
    match path {
        Some(path) => shell_basename(path),
        None => "sh".to_string(),
    }
}

/// `bash` from `/bin/bash`; a login shell reported as `-bash` keeps its name.
fn shell_basename(path: &str) -> String {
    let name = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim_start_matches('-');
    if name.is_empty() {
        "sh".to_string()
    } else {
        name.to_string()
    }
}

/// A remote window's identity and transport. Every terminal tab opens its own
/// SSH connection, but the window keeps one control connection for SFTP,
/// Git, search and its workspace state.
#[derive(Clone)]
pub(crate) struct RemoteWindow {
    pub(crate) user: String,
    pub(crate) host: String,
    pub(crate) port: u16,
    /// Login directory reported by `pwd`.
    pub(crate) home: String,
    pub(crate) shell: String,
    /// Resolved connection config used for every new shell.
    pub(crate) config: SshConfig,
    pub(crate) control: SshControl,
}

impl RemoteWindow {
    pub(crate) fn label(&self) -> String {
        if self.port == 22 {
            format!("{}@{}", self.user, self.host)
        } else {
            format!("{}@{}:{}", self.user, self.host, self.port)
        }
    }
}

/// Expand a leading `~` in a remote workspace path to the login directory the
/// remote shell reported. Only a bare `~` and `~/...` are expanded; `~user`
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
}
