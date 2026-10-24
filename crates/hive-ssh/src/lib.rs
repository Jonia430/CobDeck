//! SSH transport.
//!
//! The SSH side is deliberately a byte pipe: it opens a session channel,
//! requests a PTY and a shell, then forwards bytes and resize events to the
//! same ordered session actor that local PTYs use. Terminal correctness does
//! not depend on the transport.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, bail};
use hive_session::{SessionHandle, spawn_stream};
use russh::client::{self, Handle};
use russh::keys::known_hosts;
use russh::keys::{PrivateKeyWithHashAlg, load_secret_key, ssh_key};
use russh::{Channel, ChannelMsg, Disconnect};
use tokio::sync::Mutex;

#[derive(Clone, Debug)]
pub enum SshAuth {
    Password(String),
    Key {
        path: PathBuf,
        passphrase: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    pub cols: u16,
    pub rows: u16,
    pub scrollback: usize,
    /// Trust a host that is not in known_hosts and append its key.
    /// Key mismatches are always rejected.
    pub accept_unknown_host_key: bool,
    /// Override the known_hosts file (tests / portable installs).
    pub known_hosts_path: Option<PathBuf>,
}

impl SshConfig {
    pub fn label(&self) -> String {
        format!("{}@{}", self.user, self.host)
    }
}

struct ClientHandler {
    host: String,
    port: u16,
    known_hosts_path: PathBuf,
    accept_unknown: bool,
    error: Arc<Mutex<Option<String>>>,
}

impl client::Handler for ClientHandler {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let owned_key;
        let public_key = match key {
            russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } => key,
            russh::keys::PublicKeyOrCertificate::Certificate(cert) => {
                owned_key = ssh_key::PublicKey::new(cert.public_key().clone(), "");
                &owned_key
            }
        };

        match known_hosts::check_known_hosts_path(
            &self.host,
            self.port,
            public_key,
            &self.known_hosts_path,
        ) {
            Ok(true) => Ok(true),
            Ok(false) if self.accept_unknown => {
                known_hosts::learn_known_hosts_path(
                    &self.host,
                    self.port,
                    public_key,
                    &self.known_hosts_path,
                )
                .with_context(|| format!("failed to write {}", self.known_hosts_path.display()))?;
                Ok(true)
            }
            Ok(false) => {
                let fingerprint = public_key.fingerprint(ssh_key::HashAlg::Sha256);
                *self.error.lock().await = Some(format!(
                    "Unknown host key for {}:{} ({fingerprint}). Enable \"Trust new host key\" to add it.",
                    self.host, self.port
                ));
                Ok(false)
            }
            Err(error) => {
                *self.error.lock().await = Some(format!("Host key verification failed: {error}"));
                Ok(false)
            }
        }
    }
}

/// Connect, authenticate, request a PTY and a shell, then hand the channel to
/// the session actor. Must be called from inside a Tokio runtime; the spawned
/// channel task lives as long as that runtime.
pub async fn connect(config: SshConfig) -> anyhow::Result<SessionHandle> {
    let home = dirs::home_dir().context("cannot locate home directory")?;
    let known_hosts_path = config
        .known_hosts_path
        .clone()
        .unwrap_or_else(|| home.join(".ssh").join("known_hosts"));
    let error = Arc::new(Mutex::new(None));

    let handler = ClientHandler {
        host: config.host.clone(),
        port: config.port,
        known_hosts_path,
        accept_unknown: config.accept_unknown_host_key,
        error: error.clone(),
    };
    let ssh_config = Arc::new(client::Config {
        inactivity_timeout: Some(std::time::Duration::from_secs(60 * 60)),
        nodelay: true,
        ..Default::default()
    });

    let mut session = client::connect(ssh_config, (config.host.as_str(), config.port), handler)
        .await
        .map_err(|connect_error| {
            // The handler stores a more useful host-key message when it rejects.
            let detail = error.try_lock().ok().and_then(|guard| guard.clone());
            match detail {
                Some(detail) => anyhow::anyhow!(detail),
                None => anyhow::anyhow!("ssh connect failed: {connect_error}"),
            }
        })?;

    authenticate(&mut session, &config).await?;

    let channel = session
        .channel_open_session()
        .await
        .context("failed to open SSH session channel")?;
    channel
        .request_pty(
            true,
            "xterm-256color",
            config.cols.max(2) as u32,
            config.rows.max(1) as u32,
            0,
            0,
            &[],
        )
        .await
        .context("server rejected the PTY request")?;
    channel
        .request_shell(true)
        .await
        .context("server rejected the shell request")?;

    let label = config.label();
    let (handle, peer) = spawn_stream(config.cols, config.rows, config.scrollback, label)?;

    tokio::spawn(async move {
        run_channel(session, channel, peer).await;
    });

    Ok(handle)
}

async fn authenticate(
    session: &mut Handle<ClientHandler>,
    config: &SshConfig,
) -> anyhow::Result<()> {
    match &config.auth {
        SshAuth::Password(password) => {
            let result = session
                .authenticate_password(&config.user, password)
                .await
                .context("password authentication failed")?;
            if !result.success() {
                bail!("Authentication failed for {}@{}", config.user, config.host);
            }
        }
        SshAuth::Key { path, passphrase } => {
            let key = load_secret_key(path, passphrase.as_deref())
                .with_context(|| format!("failed to load SSH key {}", path.display()))?;
            let hash = session
                .best_supported_rsa_hash()
                .await
                .context("failed to query RSA hash support")?
                .flatten();
            let result = session
                .authenticate_publickey(
                    &config.user,
                    PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                )
                .await
                .context("public key authentication failed")?;
            if !result.success() {
                bail!(
                    "Public key authentication failed for {}@{}",
                    config.user,
                    config.host
                );
            }
        }
    }
    Ok(())
}

async fn run_channel(
    session: Handle<ClientHandler>,
    mut channel: Channel<russh::client::Msg>,
    mut peer: hive_session::StreamPeer,
) {
    loop {
        tokio::select! {
            command = peer.commands.recv() => {
                let Some(command) = command else {
                    let _ = channel.close().await;
                    break;
                };
                match command {
                    hive_session::StreamCommand::Write(bytes) => {
                        if let Err(error) = channel.data_bytes(bytes).await {
                            peer.error(format!("ssh write failed: {error}"));
                            break;
                        }
                    }
                    hive_session::StreamCommand::Resize(cols, rows) => {
                        if let Err(error) = channel
                            .window_change(cols.max(2) as u32, rows.max(1) as u32, 0, 0)
                            .await
                        {
                            peer.error(format!("ssh resize failed: {error}"));
                        }
                    }
                    hive_session::StreamCommand::Close => {
                        let _ = channel.close().await;
                        break;
                    }
                }
            }
            message = channel.wait() => {
                match message {
                    Some(ChannelMsg::Data { data }) => peer.output(&data),
                    Some(ChannelMsg::ExtendedData { data, .. }) => peer.output(&data),
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        peer.exit(Some(exit_status as i32));
                        break;
                    }
                    Some(ChannelMsg::ExitSignal { .. }) | Some(ChannelMsg::Close) | None => {
                        peer.exit(None);
                        break;
                    }
                    Some(ChannelMsg::Eof) => {}
                    _ => {}
                }
            }
        }
    }

    let _ = session
        .disconnect(Disconnect::ByApplication, "", "en")
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_format() {
        let config = SshConfig {
            host: "example.com".into(),
            port: 22,
            user: "dev".into(),
            auth: SshAuth::Password("x".into()),
            cols: 80,
            rows: 24,
            scrollback: 1000,
            accept_unknown_host_key: false,
            known_hosts_path: None,
        };
        assert_eq!(config.label(), "dev@example.com");
    }
}
