//! SSH transport and control channel.
//!
//! The terminal side is deliberately a byte pipe: one session channel carries
//! the PTY and resize events. The same connection can open independent exec and
//! SFTP channels through [`SshControl`], which is what the remote workspace
//! uses. All channels must be drained; russh's per-channel queue is bounded.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use cob_agent::{PS_COMMAND, ProcessProbe, RegistryAgent, identify_agent_from_ps};
use cob_session::{SessionHandle, spawn_stream};
use russh::client::{self, Handle};
use russh::keys::known_hosts;
use russh::keys::{PrivateKeyWithHashAlg, load_secret_key, ssh_key};
use russh::{Channel, ChannelMsg};
use russh_sftp::client::SftpSession;
use tokio::sync::{Mutex, Semaphore};

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub enum SshAuth {
    Password(String),
    Key {
        path: PathBuf,
        passphrase: Option<String>,
    },
}

impl fmt::Debug for SshAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password(_) => f.write_str("Password(***)"),
            Self::Key { path, passphrase } => f
                .debug_struct("Key")
                .field("path", path)
                .field("passphrase", &passphrase.as_ref().map(|_| "***"))
                .finish(),
        }
    }
}

#[derive(Clone)]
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
    /// Directory the interactive shell should enter after it starts. Used by
    /// remote workspace tabs so a new pane opens at the workspace root. The
    /// shell still starts as a normal login shell; the `cd` is a single
    /// quoted line written to its PTY, the same way a terminal profile would.
    pub start_dir: Option<String>,
}

impl fmt::Debug for SshConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("auth", &self.auth)
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .field("scrollback", &self.scrollback)
            .field("accept_unknown_host_key", &self.accept_unknown_host_key)
            .field("known_hosts_path", &self.known_hosts_path)
            .field("start_dir", &self.start_dir)
            .finish()
    }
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
    /// Non-fatal problem that the UI should show once connected, e.g. a host
    /// key that was trusted for the session but could not be persisted.
    warning: Arc<Mutex<Option<String>>>,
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
                // The user already accepted this key. Persisting it can fail
                // (read-only profile, sandboxed launch, a locked file); that
                // must not turn an explicit trust decision into a connection
                // failure. The session proceeds and the next connection asks
                // again.
                if let Err(error) = known_hosts::learn_known_hosts_path(
                    &self.host,
                    self.port,
                    public_key,
                    &self.known_hosts_path,
                ) {
                    let message = format!(
                        "Trusted {}:{} for this session, but could not save the key to {}: {error}",
                        self.host,
                        self.port,
                        self.known_hosts_path.display()
                    );
                    log::warn!("{message}");
                    *self.warning.lock().await = Some(message);
                }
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

/// A connected SSH session: the terminal pipe plus a control handle that can
/// open exec/SFTP channels on the same transport.
pub struct SshSession {
    pub terminal: SessionHandle,
    pub control: SshControl,
    /// Peer address resolved for this connection. Used only for display, so
    /// reconnecting to the same account later keeps the `(ip)` suffix stable.
    pub remote_ip: Option<String>,
    /// Non-fatal connection issue worth showing in the UI, such as a trusted
    /// host key that could not be written to known_hosts.
    pub warning: Option<String>,
}

#[derive(Clone)]
pub struct SshControl {
    inner: Arc<ControlInner>,
}

struct ControlInner {
    config: SshConfig,
    handle: Mutex<Option<Handle<ClientHandler>>>,
    sftp: Mutex<Option<Arc<SftpSession>>>,
    channels: Semaphore,
}

impl SshControl {
    fn new(config: SshConfig, handle: Handle<ClientHandler>) -> Self {
        Self {
            inner: Arc::new(ControlInner {
                config,
                handle: Mutex::new(Some(handle)),
                sftp: Mutex::new(None),
                channels: Semaphore::new(6),
            }),
        }
    }

    pub fn config(&self) -> &SshConfig {
        &self.inner.config
    }

    pub async fn is_connected(&self) -> bool {
        self.inner
            .handle
            .lock()
            .await
            .as_ref()
            .is_some_and(|handle| !handle.is_closed())
    }

    /// Open one session channel, bounded by a timeout.
    pub async fn open_session(&self) -> anyhow::Result<Channel<russh::client::Msg>> {
        let _permit = self
            .inner
            .channels
            .acquire()
            .await
            .context("SSH channel limit closed")?;
        let guard = self.inner.handle.lock().await;
        let handle = guard
            .as_ref()
            .context("SSH connection is closed; reconnect required")?;
        tokio::time::timeout(OPEN_TIMEOUT, handle.channel_open_session())
            .await
            .context("timed out opening SSH channel")?
            .context("server refused an SSH session channel")
    }

    /// Execute a one-shot remote command. Output is capped and the channel is
    /// closed on timeout so a hung command cannot block the connection.
    pub async fn exec(
        &self,
        command: &str,
        timeout: Duration,
        max_output: usize,
    ) -> anyhow::Result<ExecOutput> {
        let mut channel = self.open_session().await?;
        channel
            .exec(true, command)
            .await
            .context("failed to request remote exec")?;
        let mut output = ExecOutput::default();
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => {
                    output.timed_out = true;
                    break;
                }
                message = channel.wait() => {
                    match message {
                        Some(ChannelMsg::Data { data }) => {
                            if !output.push_stdout(&data, max_output) {
                                output.truncated = true;
                                break;
                            }
                        }
                        Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                            if !output.push_stderr(&data, max_output) {
                                output.truncated = true;
                                break;
                            }
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => {
                            output.exit_status = Some(exit_status);
                        }
                        Some(ChannelMsg::ExitSignal { .. }) => {}
                        Some(ChannelMsg::Failure) => {
                            output.rejected = true;
                        }
                        Some(ChannelMsg::Close) | None => break,
                        _ => {}
                    }
                }
            }
        }
        let _ = channel.close().await;
        Ok(output)
    }

    /// Execute a command with a bounded stdin payload, then drain stdout/stderr.
    /// Used for `git apply -` style patches.
    pub async fn exec_with_stdin(
        &self,
        command: &str,
        input: &[u8],
        timeout: Duration,
        max_output: usize,
    ) -> anyhow::Result<ExecOutput> {
        let mut channel = self.open_session().await?;
        channel
            .exec(true, command)
            .await
            .context("failed to request remote exec")?;
        if !input.is_empty() {
            channel
                .data_bytes(input.to_vec())
                .await
                .context("failed to write remote stdin")?;
        }
        channel
            .eof()
            .await
            .context("failed to close remote stdin")?;
        let mut output = ExecOutput::default();
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => {
                    output.timed_out = true;
                    break;
                }
                message = channel.wait() => {
                    match message {
                        Some(ChannelMsg::Data { data }) => {
                            if !output.push_stdout(&data, max_output) {
                                output.truncated = true;
                                break;
                            }
                        }
                        Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                            if !output.push_stderr(&data, max_output) {
                                output.truncated = true;
                                break;
                            }
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => {
                            output.exit_status = Some(exit_status);
                        }
                        Some(ChannelMsg::Failure) => output.rejected = true,
                        Some(ChannelMsg::Close) | None => break,
                        _ => {}
                    }
                }
            }
        }
        let _ = channel.close().await;
        Ok(output)
    }

    /// Attribute an agent to the pane from the remote process tree.
    ///
    /// The probe runs `echo $$; ps …` on an exec channel. That shell is a child
    /// of the connection's sshd, which also parents the interactive shell, so
    /// the root's descendants are this pane's processes and no other login
    /// session can leak in. `Unavailable` (missing `ps`, timeout, truncated or
    /// unexpected tree) must leave the current badge alone.
    pub async fn probe_agent(
        &self,
        registry: &[RegistryAgent],
        timeout: Duration,
        max_output: usize,
    ) -> ProcessProbe {
        let Ok(output) = self.exec(PS_COMMAND, timeout, max_output).await else {
            return ProcessProbe::Unavailable;
        };
        if output.timed_out || output.rejected || output.truncated || output.stdout.is_empty() {
            return ProcessProbe::Unavailable;
        }
        identify_agent_from_ps(&output.stdout_text(), registry)
    }

    /// Lazily open an SFTP subsystem over the shared connection.
    pub async fn sftp(&self) -> anyhow::Result<Arc<SftpSession>> {
        if let Some(sftp) = self.inner.sftp.lock().await.clone() {
            return Ok(sftp);
        }
        let mut channel = self.open_session().await?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .context("failed to request the SFTP subsystem")?;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match channel.wait().await {
                    Some(ChannelMsg::Success) => return Ok::<(), anyhow::Error>(()),
                    Some(ChannelMsg::Failure) => bail!("server refused the SFTP subsystem"),
                    Some(ChannelMsg::Close) | None => bail!("channel closed during SFTP handshake"),
                    _ => {}
                }
            }
        })
        .await
        .context("timed out waiting for the SFTP subsystem")??;
        let sftp = SftpSession::new(channel.into_stream())
            .await
            .context("failed to initialize SFTP")?;
        sftp.set_timeout(30);
        let sftp = Arc::new(sftp);
        *self.inner.sftp.lock().await = Some(sftp.clone());
        Ok(sftp)
    }

    pub async fn shutdown(&self) {
        let handle = self.inner.handle.lock().await.take();
        if let Some(handle) = handle {
            let _ = handle
                .disconnect(russh::Disconnect::ByApplication, "", "en")
                .await;
        }
    }
}

#[derive(Default, Clone, Debug)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_status: Option<u32>,
    pub timed_out: bool,
    pub truncated: bool,
    pub rejected: bool,
}

impl ExecOutput {
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).to_string()
    }

    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).to_string()
    }

    fn push_stdout(&mut self, data: &[u8], max: usize) -> bool {
        if self.stdout.len() >= max {
            return false;
        }
        let take = data.len().min(max - self.stdout.len());
        self.stdout.extend_from_slice(&data[..take]);
        take == data.len()
    }

    fn push_stderr(&mut self, data: &[u8], max: usize) -> bool {
        if self.stderr.len() >= max {
            return false;
        }
        let take = data.len().min(max - self.stderr.len());
        self.stderr.extend_from_slice(&data[..take]);
        take == data.len()
    }
}

/// Connect and start a shell. This keeps the old convenience signature; the
/// control handle lives inside the channel task for the terminal's lifetime.
pub async fn connect(config: SshConfig) -> anyhow::Result<SessionHandle> {
    Ok(connect_session(config).await?.terminal)
}

/// Connect and return both the terminal and the shared control channel.
pub async fn connect_session(config: SshConfig) -> anyhow::Result<SshSession> {
    let home = dirs::home_dir().context("cannot locate home directory")?;
    let known_hosts_path = config
        .known_hosts_path
        .clone()
        .unwrap_or_else(|| home.join(".ssh").join("known_hosts"));
    let error = Arc::new(Mutex::new(None));
    let warning = Arc::new(Mutex::new(None));

    let handler = ClientHandler {
        host: config.host.clone(),
        port: config.port,
        known_hosts_path,
        accept_unknown: config.accept_unknown_host_key,
        error: error.clone(),
        warning: warning.clone(),
    };
    let ssh_config = Arc::new(client::Config {
        inactivity_timeout: Some(Duration::from_secs(60 * 60)),
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    });
    let remote_ip = resolve_remote_ip(&config.host, config.port).await;

    let mut session = client::connect(ssh_config, (config.host.as_str(), config.port), handler)
        .await
        .map_err(|connect_error| {
            let detail = error.try_lock().ok().and_then(|guard| guard.clone());
            match detail {
                Some(detail) => anyhow::anyhow!(detail),
                None => anyhow::anyhow!("ssh connect failed: {connect_error}"),
            }
        })?;

    authenticate(&mut session, &config).await?;

    let control = SshControl::new(config.clone(), session);
    let channel = control.open_session().await?;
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
    if let Some(dir) = config.start_dir.as_deref().filter(|dir| !dir.is_empty()) {
        if !dir.starts_with('/') || dir.contains('\0') {
            bail!("remote start directory must be an absolute POSIX path: {dir}");
        }
        // The shell has not printed its prompt yet, but PTY input is buffered
        // by the server until it does. One quoted line is enough to enter the
        // workspace root; no output is parsed or replayed.
        let command = format!("cd -- {}\r", posix_quote(dir));
        channel
            .data_bytes(command.into_bytes())
            .await
            .context("failed to send the remote start directory")?;
    }

    let label = config.label();
    let (handle, peer) = spawn_stream(config.cols, config.rows, config.scrollback, label)?;

    let task_control = control.clone();
    tokio::spawn(async move {
        run_channel(task_control, channel, peer).await;
    });

    Ok(SshSession {
        terminal: handle,
        control,
        remote_ip,
        warning: warning.lock().await.clone(),
    })
}

/// Quote a value for a POSIX shell single-quoted argument. Newlines inside
/// single quotes are literal, so only the quote character itself needs care.
fn posix_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Best-effort peer address for the UI. The transport still connects with the
/// configured hostname so DNS failover and `known_hosts` checking keep their
/// usual semantics; this value is metadata only.
async fn resolve_remote_ip(host: &str, port: u16) -> Option<String> {
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return Some(ip.to_string());
    }
    tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .ok()?
    .ok()?
    .next()
    .map(|address| address.ip().to_string())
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
    _control: SshControl,
    mut channel: Channel<russh::client::Msg>,
    mut peer: cob_session::StreamPeer,
) {
    loop {
        tokio::select! {
            command = peer.commands.recv() => {
                let Some(command) = command else {
                    let _ = channel.close().await;
                    break;
                };
                match command {
                    cob_session::StreamCommand::Write(bytes) => {
                        if let Err(error) = channel.data_bytes(bytes).await {
                            peer.error(format!("ssh write failed: {error}"));
                            break;
                        }
                    }
                    cob_session::StreamCommand::Resize(cols, rows) => {
                        if let Err(error) = channel
                            .window_change(cols.max(2) as u32, rows.max(1) as u32, 0, 0)
                            .await
                        {
                            peer.error(format!("ssh resize failed: {error}"));
                        }
                    }
                    cob_session::StreamCommand::Close => {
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
            start_dir: None,
        };
        assert_eq!(config.label(), "dev@example.com");
        let debug = format!("{config:?}");
        assert!(!debug.contains("x\""));
        assert!(debug.contains("Password(***)"));
    }

    #[test]
    fn start_dir_is_quoted_for_posix_shells() {
        assert_eq!(posix_quote("/srv/my app"), "'/srv/my app'");
        assert_eq!(posix_quote("/srv/it's"), "'/srv/it'\\''s'");
        // Newlines stay inside the quotes instead of ending the command.
        assert_eq!(posix_quote("/srv/a\nb"), "'/srv/a\nb'");
    }

    #[test]
    fn output_caps() {
        let mut output = ExecOutput::default();
        assert!(!output.push_stdout(b"hello", 3));
        assert_eq!(output.stdout.len(), 3);
        assert!(!output.push_stdout(b"more", 3));
    }

    /// Trusting an unknown host must not fail just because the key cannot be
    /// persisted (read-only profile, sandboxed launch, locked file).
    #[cfg(windows)]
    #[tokio::test]
    async fn trusted_key_survives_an_unwritable_known_hosts() {
        use russh::client::Handler as _;
        use russh::keys::ssh_key;
        use russh::keys::ssh_key::rand_core::UnwrapErr;

        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("known_hosts");
        std::fs::write(&path, b"").expect("empty known_hosts");
        let mut permissions = std::fs::metadata(&path).expect("metadata").permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions).expect("read-only");

        let mut rng = UnwrapErr(getrandom::SysRng);
        let private =
            ssh_key::PrivateKey::random(&mut rng, ssh_key::Algorithm::Ed25519).expect("test key");
        let key = russh::keys::PublicKeyOrCertificate::PublicKey {
            key: private.public_key().clone(),
            hash_alg: None,
        };

        let error = Arc::new(Mutex::new(None));
        let warning = Arc::new(Mutex::new(None));
        let mut handler = ClientHandler {
            host: "example.test".into(),
            port: 22,
            known_hosts_path: path.clone(),
            accept_unknown: true,
            error: error.clone(),
            warning: warning.clone(),
        };

        let accepted = handler.check_server_key(&key).await.expect("trusted");
        assert!(accepted, "the connection must proceed for this session");
        let warning = warning.lock().await.clone().expect("warning");
        assert!(
            warning.contains("could not save the key"),
            "unexpected warning: {warning}"
        );
        assert!(error.lock().await.is_none());

        let mut permissions = std::fs::metadata(&path).expect("metadata").permissions();
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(&path, permissions);
    }
}
