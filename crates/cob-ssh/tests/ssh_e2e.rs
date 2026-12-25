//! End-to-end SSH test against an in-process russh server.
//!
//! It exercises the real path: TCP, host-key trust, public-key auth, session
//! channel, PTY request, shell request, byte forwarding, and the session actor.

use std::collections::HashSet;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cob_ssh::{ShellAnchor, SshAuth, SshConfig, SshSession, connect, connect_session};
use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::rand_core::UnwrapErr;
use russh::keys::{Algorithm, PrivateKey};
use russh::server::{Auth, ChannelOpenHandle, Handler as ServerHandler, Msg, Server as _};
use russh::{Channel, ChannelId, ChannelOpenFailure};
use tokio::net::TcpListener;

const RECONNECT_WORKSPACES: usize = 4;
const RECONNECT_PANES_PER_WORKSPACE: usize = 25;
const RECONNECT_TOTAL_PANES: usize = RECONNECT_WORKSPACES * RECONNECT_PANES_PER_WORKSPACE;

async fn wait_for_terminal_text(
    handle: &cob_session::SessionHandle,
    needle: &str,
    timeout: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if handle
            .frames()
            .peek()
            .is_some_and(|frame| frame.visible_text().contains(needle))
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    false
}

async fn wait_for_terminal_exit(handle: &cob_session::SessionHandle, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if handle.meta().status.is_terminal() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// A shared-connection `ps` snapshot shaped like the real probe: the `echo $$`
/// line, then two login shells with different agents under the same sshd.
const SYNTHETIC_PS: &str = "200\n\
100 1 sshd: tester [priv]\n\
150 100 150 150 150 pts/1 Sun Dec 14 14:02:50 2026 -bash\n\
300 150 claude --resume\n\
160 100 160 160 160 pts/2 Sun Dec 14 14:02:40 2026 -zsh\n\
310 160 codex\n\
200 100 sh -c echo $$\n\
";

fn synthetic_start(pid: u32) -> &'static str {
    if pid == 160 {
        "Sun Dec 14 14:02:40 2026"
    } else {
        "Sun Dec 14 14:02:50 2026"
    }
}

fn synthetic_tty(pid: u32) -> &'static str {
    if pid == 160 { "pts/2" } else { "pts/1" }
}

const DYNAMIC_PS_HEADER: &str = "    PID    PPID    PGID     SID   TPGID TT COMMAND";

#[derive(Clone)]
struct SyntheticShell {
    outer_pid: u32,
    inner_pid: u32,
    started_at: String,
    tty: String,
    agent_pid: u32,
    agent: &'static str,
}

#[derive(Default)]
struct AuthProbe {
    in_flight: AtomicUsize,
    peak: AtomicUsize,
}

struct EchoServer {
    /// Answer `PS_COMMAND` with [`SYNTHETIC_PS`] instead of the exec stub.
    synthetic_ps: bool,
    /// Emit a fresh csh-wrapper terminal branch for every shell_request and
    /// report those branches through PS_COMMAND.
    dynamic_shells: bool,
    /// Per-connection session limit, matching OpenSSH's `MaxSessions`.
    max_sessions: usize,
    connections: Option<Arc<AtomicUsize>>,
    active_connections: Option<Arc<AtomicUsize>>,
    active_channels: Option<Arc<AtomicUsize>>,
    /// Global limit on concurrent session channels across all connections;
    /// `None` means unlimited.
    max_channels: Option<usize>,
    peak_channels: Option<Arc<AtomicUsize>>,
    reject_next_resource: Option<Arc<AtomicBool>>,
    /// While set, every session channel open is rejected with
    /// `ResourceShortage`.
    always_reject_resource: Option<Arc<AtomicBool>>,
    reject_auth: Option<Arc<AtomicBool>>,
    auth_delay: Option<Duration>,
    auth_probe: Option<Arc<AuthProbe>>,
    /// Connection ids (0-based in accept order) whose session channels are
    /// rejected with `ConnectFailed`.
    fail_channel_connections: Option<Arc<Mutex<HashSet<usize>>>>,
    /// Connection ids whose channel-open requests never receive a reply.
    hang_channel_connections: Option<Arc<Mutex<HashSet<usize>>>>,
    exec_requests: Option<Arc<AtomicUsize>>,
    hang_exec_requests: Option<Arc<AtomicBool>>,
    next_connection_id: usize,
}

impl EchoServer {
    fn new() -> Self {
        Self {
            synthetic_ps: false,
            dynamic_shells: false,
            max_sessions: usize::MAX,
            connections: None,
            active_connections: None,
            active_channels: None,
            max_channels: None,
            peak_channels: None,
            reject_next_resource: None,
            always_reject_resource: None,
            reject_auth: None,
            auth_delay: None,
            auth_probe: None,
            fail_channel_connections: None,
            hang_channel_connections: None,
            exec_requests: None,
            hang_exec_requests: None,
            next_connection_id: 0,
        }
    }

    fn with_session_limit(max_sessions: usize) -> Self {
        Self {
            max_sessions,
            ..Self::new()
        }
    }
}

impl russh::server::Server for EchoServer {
    type Handler = EchoHandler;

    fn new_client(&mut self, _peer: Option<std::net::SocketAddr>) -> Self::Handler {
        if let Some(connections) = &self.connections {
            connections.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(active) = &self.active_connections {
            active.fetch_add(1, Ordering::SeqCst);
        }
        let connection_id = self.next_connection_id;
        self.next_connection_id += 1;
        EchoHandler {
            synthetic_ps: self.synthetic_ps,
            dynamic_shells: self.dynamic_shells,
            max_sessions: self.max_sessions,
            active_connections: self.active_connections.clone(),
            active_channels: self.active_channels.clone(),
            max_channels: self.max_channels,
            peak_channels: self.peak_channels.clone(),
            reject_next_resource: self.reject_next_resource.clone(),
            always_reject_resource: self.always_reject_resource.clone(),
            reject_auth: self.reject_auth.clone(),
            auth_delay: self.auth_delay,
            auth_probe: self.auth_probe.clone(),
            fail_channel_connections: self.fail_channel_connections.clone(),
            hang_channel_connections: self.hang_channel_connections.clone(),
            exec_requests: self.exec_requests.clone(),
            hang_exec_requests: self.hang_exec_requests.clone(),
            connection_id,
            open_channels: 0,
            next_shell_pid: 150,
            last_shell_pid: None,
            cwd_probes: 0,
            shells: Vec::new(),
        }
    }
}

struct EchoHandler {
    synthetic_ps: bool,
    dynamic_shells: bool,
    max_sessions: usize,
    active_connections: Option<Arc<AtomicUsize>>,
    active_channels: Option<Arc<AtomicUsize>>,
    max_channels: Option<usize>,
    peak_channels: Option<Arc<AtomicUsize>>,
    reject_next_resource: Option<Arc<AtomicBool>>,
    always_reject_resource: Option<Arc<AtomicBool>>,
    reject_auth: Option<Arc<AtomicBool>>,
    auth_delay: Option<Duration>,
    auth_probe: Option<Arc<AuthProbe>>,
    fail_channel_connections: Option<Arc<Mutex<HashSet<usize>>>>,
    hang_channel_connections: Option<Arc<Mutex<HashSet<usize>>>>,
    exec_requests: Option<Arc<AtomicUsize>>,
    hang_exec_requests: Option<Arc<AtomicBool>>,
    connection_id: usize,
    open_channels: usize,
    next_shell_pid: u32,
    last_shell_pid: Option<u32>,
    cwd_probes: u32,
    shells: Vec<SyntheticShell>,
}

impl Drop for EchoHandler {
    fn drop(&mut self) {
        if let Some(active) = &self.active_connections {
            active.fetch_sub(1, Ordering::SeqCst);
        }
        if self.open_channels > 0
            && let Some(active) = &self.active_channels
        {
            active.fetch_sub(self.open_channels, Ordering::SeqCst);
        }
    }
}

impl ServerHandler for EchoHandler {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: &russh::keys::ssh_key::PublicKey,
    ) -> Result<Auth, Self::Error> {
        if self
            .reject_auth
            .as_ref()
            .is_some_and(|reject| reject.load(Ordering::SeqCst))
        {
            return Ok(Auth::Reject {
                proceed_with_methods: None,
                partial_success: false,
            });
        }
        if let Some(delay) = self.auth_delay {
            let active = self
                .auth_probe
                .as_ref()
                .map(|probe| probe.in_flight.fetch_add(1, Ordering::SeqCst) + 1);
            if let (Some(active), Some(probe)) = (active, &self.auth_probe) {
                probe.peak.fetch_max(active, Ordering::SeqCst);
            }
            tokio::time::sleep(delay).await;
            if let Some(probe) = &self.auth_probe {
                probe.in_flight.fetch_sub(1, Ordering::SeqCst);
            }
        }
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        if self.fail_channel_connections.as_ref().is_some_and(|ids| {
            ids.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(&self.connection_id)
        }) {
            reply.reject(ChannelOpenFailure::ConnectFailed).await;
            return Ok(());
        }
        if self.hang_channel_connections.as_ref().is_some_and(|ids| {
            ids.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(&self.connection_id)
        }) {
            // Simulate a half-open transport: never answer this request
            // within the client's per-link probe window.
            tokio::time::sleep(Duration::from_secs(5)).await;
            return Ok(());
        }
        if self
            .always_reject_resource
            .as_ref()
            .is_some_and(|reject| reject.load(Ordering::SeqCst))
        {
            reply.reject(ChannelOpenFailure::ResourceShortage).await;
            return Ok(());
        }
        if self
            .reject_next_resource
            .as_ref()
            .is_some_and(|reject| reject.swap(false, Ordering::SeqCst))
        {
            reply.reject(ChannelOpenFailure::ResourceShortage).await;
            return Ok(());
        }
        if self.max_channels.is_some_and(|max| {
            self.active_channels
                .as_ref()
                .is_some_and(|active| active.load(Ordering::SeqCst) >= max)
        }) {
            reply
                .reject(ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }
        if self.open_channels >= self.max_sessions {
            reply
                .reject(ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }
        self.open_channels += 1;
        if let Some(active) = &self.active_channels {
            active.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(peak) = &self.peak_channels {
            peak.fetch_max(self.open_channels, Ordering::SeqCst);
        }
        reply.accept().await;
        Ok(())
    }

    async fn channel_close(
        &mut self,
        _channel: ChannelId,
        _session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        if self.open_channels > 0 {
            self.open_channels -= 1;
            if let Some(active) = &self.active_channels {
                active.fetch_sub(1, Ordering::SeqCst);
            }
        }
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        _name: &str,
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        if self.dynamic_shells {
            let outer_pid = self.next_shell_pid;
            let inner_pid = outer_pid + 1;
            self.next_shell_pid += 10;
            let index = self.shells.len() as u32;
            self.shells.push(SyntheticShell {
                outer_pid,
                inner_pid,
                started_at: format!("Sun Dec 14 14:02:{:02} 2026", 50 + index),
                tty: format!("pts/{}", index + 1),
                agent_pid: 500 + index * 10,
                agent: if index % 2 == 0 { "claude" } else { "codex" },
            });
        } else if self.last_shell_pid.is_none() {
            self.last_shell_pid = Some(self.next_shell_pid);
            self.next_shell_pid += 10;
        }
        session.channel_success(channel)?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        command: &[u8],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        if let Some(exec_requests) = &self.exec_requests {
            exec_requests.fetch_add(1, Ordering::SeqCst);
        }
        if self
            .hang_exec_requests
            .as_ref()
            .is_some_and(|hang| hang.load(Ordering::SeqCst))
        {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while self
                .hang_exec_requests
                .as_ref()
                .is_some_and(|hang| hang.load(Ordering::SeqCst))
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            if self
                .hang_exec_requests
                .as_ref()
                .is_some_and(|hang| hang.load(Ordering::SeqCst))
            {
                return Ok(());
            }
        }
        session.channel_success(channel)?;
        let command = String::from_utf8_lossy(command);
        if let (Some(before_token), Some(after_token)) = (
            command_marker_token(&command, "COBDECK_CWD_BEFORE:"),
            command_marker_token(&command, "COBDECK_CWD_AFTER:"),
        ) && let Some(pid) = self.last_shell_pid
        {
            let started_at = synthetic_start(pid);
            let after_started_at = if self.cwd_probes == 0 {
                started_at
            } else {
                "Sun Dec 14 14:02:51 2026"
            };
            self.cwd_probes += 1;
            let tty = synthetic_tty(pid);
            let marker = format!(
                "\x1eCOBDECK_CWD_BEFORE:{before_token}:{started_at}\t{pid}\t{tty}\x1f/srv/app\n\
                 \x1eCOBDECK_CWD_AFTER:{after_token}:{after_started_at}\t{pid}\t{tty}\x1f"
            );
            session.data(channel, marker.into_bytes())?;
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            session.close(channel)?;
            return Ok(());
        }
        if command.contains("slow-ok") {
            tokio::time::sleep(Duration::from_millis(700)).await;
            session.data(channel, b"slow-ok\n".to_vec())?;
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            session.close(channel)?;
            return Ok(());
        }
        // Match the probe by its column list rather than by a specific `ps`
        // flag form, so adding fallbacks to `PS_COMMAND` does not break the
        // synthetic server.
        let is_probe = command.contains("pid,ppid,args");
        let dynamic = if self.dynamic_shells && is_probe {
            Some(self.dynamic_ps())
        } else {
            None
        };
        let stdout: &[u8] = if let Some(dynamic) = dynamic.as_deref() {
            dynamic.as_bytes()
        } else if self.synthetic_ps && is_probe {
            SYNTHETIC_PS.as_bytes()
        } else {
            b"exec-ok\n"
        };
        session.data(channel, stdout.to_vec())?;
        if !(self.synthetic_ps && is_probe) {
            session.extended_data(channel, 1, b"exec-err\n".to_vec())?;
        }
        session.exit_status_request(channel, 0)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        let text = String::from_utf8_lossy(data);
        if text.trim() == "FLOOD" {
            // Drive one shell channel far beyond what a terminal actor can
            // consume immediately. The handler must return so the server
            // session can keep servicing sibling channels on the transport.
            let handle = session.handle();
            tokio::spawn(async move {
                let chunk = "\x1b[31m0123456789abcdef0123456789abcdef0123456789abcdef\x1b[0m\r\n"
                    .repeat(32)
                    .into_bytes();
                for index in 0..16384usize {
                    if handle.data(channel, chunk.clone()).await.is_err() {
                        break;
                    }
                    if index % 16 == 15 {
                        tokio::task::yield_now().await;
                    }
                }
            });
            return Ok(());
        }
        let reply = format!("ECHO:{}\r\n", text.trim_end());
        session.data(channel, reply.into_bytes())?;
        Ok(())
    }
}

impl EchoHandler {
    fn dynamic_ps(&self) -> String {
        let mut output = format!(
            "700\n{DYNAMIC_PS_HEADER}\n\
             100 1 100 100 -1 ? sshd: tester@notty\n"
        );
        for shell in &self.shells {
            output.push_str(&format!(
                "{} 100 {} {} {} {} {} /usr/bin/csh -c csh\n",
                shell.outer_pid,
                shell.outer_pid,
                shell.outer_pid,
                shell.inner_pid,
                shell.tty,
                shell.started_at,
            ));
            output.push_str(&format!(
                "{} {} {} {} {} {} {} -sh\n",
                shell.inner_pid,
                shell.outer_pid,
                shell.inner_pid,
                shell.outer_pid,
                shell.inner_pid,
                shell.tty,
                shell.started_at,
            ));
            output.push_str(&format!(
                "{} {} /usr/local/bin/{}\n",
                shell.agent_pid, shell.inner_pid, shell.agent,
            ));
        }
        output.push_str("700 100 700 100 -1 ? sh -c echo $$; ps\n");
        output
    }
}

fn command_marker_token<'a>(command: &'a str, marker: &str) -> Option<&'a str> {
    let (_, tail) = command.rsplit_once(marker)?;
    let (token, _) = tail.split_once(":%s")?;
    Some(token)
}

async fn local_session(server: EchoServer) -> (SshSession, tempfile::TempDir) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut rng = UnwrapErr(getrandom::SysRng);
    let server_config = Arc::new(russh::server::Config {
        inactivity_timeout: Some(Duration::from_secs(60)),
        keys: vec![PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap()],
        ..Default::default()
    });
    tokio::spawn(async move {
        let mut server = server;
        let _ = server.run_on_socket(server_config, &listener).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let key_path: PathBuf = dir.path().join("id_ed25519");
    std::fs::write(&key_path, key.to_openssh(LineEnding::LF).unwrap()).unwrap();
    let session = connect_session(SshConfig {
        host: "127.0.0.1".to_string(),
        port,
        user: "tester".to_string(),
        auth: SshAuth::Key {
            path: key_path,
            passphrase: None,
        },
        cols: 80,
        rows: 24,
        scrollback: 1000,
        accept_unknown_host_key: true,
        known_hosts_path: Some(dir.path().join("known_hosts")),
        known_hosts_fallback_path: None,
        inactivity_timeout: None,
        max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
        idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
    })
    .await
    .expect("ssh connect");
    (session, dir)
}

async fn spawn_and_connect(
    server: EchoServer,
    edit: impl FnOnce(&mut SshConfig),
) -> (SshSession, SshConfig, tempfile::TempDir) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut rng = UnwrapErr(getrandom::SysRng);
    let server_config = Arc::new(russh::server::Config {
        inactivity_timeout: Some(Duration::from_secs(60)),
        keys: vec![PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap()],
        ..Default::default()
    });
    tokio::spawn(async move {
        let mut server = server;
        let _ = server.run_on_socket(server_config, &listener).await;
    });
    let dir = tempfile::tempdir().unwrap();
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let key_path: PathBuf = dir.path().join("id_ed25519");
    std::fs::write(&key_path, key.to_openssh(LineEnding::LF).unwrap()).unwrap();
    let mut config = SshConfig {
        host: "127.0.0.1".to_string(),
        port,
        user: "tester".to_string(),
        auth: SshAuth::Key {
            path: key_path,
            passphrase: None,
        },
        cols: 80,
        rows: 24,
        scrollback: 1000,
        accept_unknown_host_key: true,
        known_hosts_path: Some(dir.path().join("known_hosts")),
        known_hosts_fallback_path: None,
        inactivity_timeout: None,
        max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
        idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
    };
    edit(&mut config);
    let session = connect_session(config.clone()).await.expect("ssh connect");
    (session, config, dir)
}

struct RunningEchoServer {
    handle: russh::server::RunningServerHandle,
    task: tokio::task::JoinHandle<(TcpListener, io::Result<()>)>,
    connections: Arc<AtomicUsize>,
    peak_channels: Arc<AtomicUsize>,
}

impl RunningEchoServer {
    async fn start(listener: TcpListener, config: Arc<russh::server::Config>) -> Self {
        let (handle_tx, handle_rx) = tokio::sync::oneshot::channel();
        let connections = Arc::new(AtomicUsize::new(0));
        let peak_channels = Arc::new(AtomicUsize::new(0));
        let counters = (connections.clone(), peak_channels.clone());
        let task = tokio::spawn(async move {
            let mut server = EchoServer {
                connections: Some(counters.0),
                peak_channels: Some(counters.1),
                ..EchoServer::new()
            };
            let running = server.run_on_socket(config, &listener);
            let handle = running.handle();
            let _ = handle_tx.send(handle);
            let result = running.await;
            (listener, result)
        });
        Self {
            handle: handle_rx.await.expect("running SSH server handle"),
            task,
            connections,
            peak_channels,
        }
    }

    async fn stop(self) -> TcpListener {
        self.handle.shutdown("test reconnect".to_string());
        let (listener, result) = self.task.await.expect("SSH server task");
        result.expect("SSH server shutdown");
        listener
    }
}

async fn wait_until_disconnected(control: &cob_ssh::SshControl, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if !control.is_connected().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    false
}

/// Opens all 100 shells eagerly to stress transport-pool growth and channel
/// budgets. Deferred UI activation is covered by the desktop app-state tests;
/// this helper does not model a deferred restore.
async fn open_four_workspaces_with_100_panes_eagerly(
    initial: SshSession,
    config: &SshConfig,
) -> Vec<SshSession> {
    let control = initial.control.clone();
    let mut panes = vec![(0usize, initial)];
    for index in 1..RECONNECT_TOTAL_PANES {
        panes.push((
            index,
            control
                .open_shell(config)
                .await
                .unwrap_or_else(|error| panic!("pane {index} failed to open: {error:#}")),
        ));
    }
    panes.sort_by_key(|(index, _)| *index);
    assert_eq!(panes.len(), RECONNECT_TOTAL_PANES);
    for workspace in 0..RECONNECT_WORKSPACES {
        let start = workspace * RECONNECT_PANES_PER_WORKSPACE;
        let end = start + RECONNECT_PANES_PER_WORKSPACE;
        assert!(
            panes[start..end]
                .iter()
                .all(|(index, _)| *index / RECONNECT_PANES_PER_WORKSPACE == workspace),
            "workspace {workspace} did not receive its full pane set"
        );
    }

    let mut checks = tokio::task::JoinSet::new();
    for (index, shell) in panes {
        let workspace = index / RECONNECT_PANES_PER_WORKSPACE;
        let pane = index % RECONNECT_PANES_PER_WORKSPACE;
        let tag = format!("workspace-{workspace}-pane-{pane}");
        shell.terminal.write_text(format!("{tag}\r"));
        let expected = tag.clone();
        checks.spawn(async move {
            let echoed =
                wait_for_terminal_text(&shell.terminal, &expected, Duration::from_secs(5)).await;
            (tag, shell, echoed)
        });
    }

    let mut panes = Vec::with_capacity(RECONNECT_TOTAL_PANES);
    while let Some(result) = checks.join_next().await {
        let (tag, shell, echoed) = result.expect("terminal-check task panicked");
        assert!(echoed, "terminal {tag} did not become interactive");
        panes.push(shell);
    }
    panes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connects_authenticates_and_echoes() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut rng = UnwrapErr(getrandom::SysRng);
    let server_config = Arc::new(russh::server::Config {
        inactivity_timeout: Some(Duration::from_secs(60)),
        keys: vec![PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap()],
        ..Default::default()
    });
    let mut server = EchoServer::new();
    tokio::spawn(async move {
        let _ = server.run_on_socket(server_config, &listener).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let key_path: PathBuf = dir.path().join("id_ed25519");
    std::fs::write(&key_path, key.to_openssh(LineEnding::LF).unwrap()).unwrap();

    let handle = connect(SshConfig {
        host: "127.0.0.1".to_string(),
        port,
        user: "tester".to_string(),
        auth: SshAuth::Key {
            path: key_path,
            passphrase: None,
        },
        cols: 80,
        rows: 24,
        scrollback: 1000,
        accept_unknown_host_key: true,
        known_hosts_path: Some(dir.path().join("known_hosts")),
        known_hosts_fallback_path: None,
        inactivity_timeout: None,
        max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
        idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
    })
    .await
    .expect("ssh connect");

    handle.write(b"hello\r");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(frame) = handle.frames().peek() {
            if frame.visible_text().contains("ECHO:hello") {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server output did not reach the terminal"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn control_exec_expands_the_transport_pool_and_keeps_exec_available() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut rng = UnwrapErr(getrandom::SysRng);
    let server_config = Arc::new(russh::server::Config {
        inactivity_timeout: Some(Duration::from_secs(60)),
        keys: vec![PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap()],
        ..Default::default()
    });
    let connections = Arc::new(AtomicUsize::new(0));
    let peak_channels = Arc::new(AtomicUsize::new(0));
    let mut server = EchoServer {
        connections: Some(connections.clone()),
        peak_channels: Some(peak_channels.clone()),
        ..EchoServer::new()
    };
    tokio::spawn(async move {
        let _ = server.run_on_socket(server_config, &listener).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let key_path: PathBuf = dir.path().join("id_ed25519");
    std::fs::write(&key_path, key.to_openssh(LineEnding::LF).unwrap()).unwrap();

    let config = SshConfig {
        host: "127.0.0.1".to_string(),
        port,
        user: "tester".to_string(),
        auth: SshAuth::Key {
            path: key_path,
            passphrase: None,
        },
        cols: 80,
        rows: 24,
        scrollback: 1000,
        accept_unknown_host_key: true,
        known_hosts_path: Some(dir.path().join("known_hosts")),
        known_hosts_fallback_path: None,
        inactivity_timeout: None,
        max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
        idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
    };
    let session = connect_session(config.clone()).await.expect("ssh connect");

    // Each shell fills its own transport by default. Asking for more terminals
    // must transparently authenticate another transport and keep opening panes.
    let mut opening = tokio::task::JoinSet::new();
    for _ in 0..10 {
        let control = session.control.clone();
        let config = config.clone();
        opening.spawn(async move { control.open_shell(&config).await });
    }
    let mut shells = Vec::new();
    while let Some(result) = opening.join_next().await {
        shells.push(
            result
                .expect("shell-opening task panicked")
                .unwrap_or_else(|error| panic!("additional shell: {error:#}")),
        );
    }
    for shell in &shells {
        assert!(shell.control.is_connected().await);
    }
    assert_eq!(
        connections.load(Ordering::SeqCst),
        11,
        "eleven shells must use one transport each by default"
    );
    assert!(
        peak_channels.load(Ordering::SeqCst) <= 10,
        "one transport must never exceed its SSH channel budget"
    );

    let output = session
        .control
        .exec("probe", Duration::from_secs(5), 4096)
        .await
        .expect("exec");
    assert_eq!(output.exit_status, Some(0));
    assert!(output.stdout_text().contains("exec-ok"));
    assert!(output.stderr_text().contains("exec-err"));
    assert!(!output.timed_out);

    // The stub server has no process tree, so the probe must stay
    // Unavailable rather than claiming the pane has no agent.
    let probe = session
        .control
        .probe_agent(
            None,
            &cob_agent::resolve_registry(&[], &[]),
            Duration::from_secs(5),
            4096,
        )
        .await;
    assert_eq!(probe, cob_agent::ProcessProbe::Unavailable);
    for shell in &shells {
        shell.terminal.kill();
    }
    session.terminal.kill();
    session.control.shutdown().await;
    assert!(!session.control.is_connected().await);
    let error = match session.control.open_shell(&config).await {
        Ok(_) => panic!("a shut-down pool must not open another transport"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("connection is closed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn flooded_shell_does_not_block_a_sibling_on_its_own_transport() {
    let connections = Arc::new(AtomicUsize::new(0));
    let server = EchoServer {
        connections: Some(connections.clone()),
        ..EchoServer::new()
    };
    let (first, config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = first.control.clone();
    let sibling = control.open_shell(&config).await.expect("second shell");
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "one shell per transport gives each terminal its own connection"
    );

    first.terminal.write_text("FLOOD\r");
    tokio::time::sleep(Duration::from_millis(100)).await;
    sibling.terminal.write_text("after-flood\r");
    assert!(
        wait_for_terminal_text(
            &sibling.terminal,
            "ECHO:after-flood",
            Duration::from_secs(5)
        )
        .await,
        "backpressure on one shell channel must not freeze its sibling transport"
    );

    kill_and_shutdown(&control, vec![first, sibling]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_one_shell_per_transport_uses_a_dedicated_transport_per_shell() {
    let connections = Arc::new(AtomicUsize::new(0));
    let server = EchoServer {
        connections: Some(connections.clone()),
        ..EchoServer::new()
    };
    let (first, config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = first.control.clone();
    let second = control.open_shell(&config).await.expect("second shell");
    let third = control.open_shell(&config).await.expect("third shell");
    assert_eq!(
        connections.load(Ordering::SeqCst),
        3,
        "one shell per transport must authenticate one connection for each terminal"
    );

    second.terminal.kill();
    first.terminal.write_text("first-after\r");
    third.terminal.write_text("third-after\r");
    assert!(
        wait_for_terminal_text(&first.terminal, "ECHO:first-after", Duration::from_secs(5)).await
    );
    assert!(
        wait_for_terminal_text(&third.terminal, "ECHO:third-after", Duration::from_secs(5)).await
    );

    kill_and_shutdown(&control, vec![first, third]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_max_sessions_one_keeps_shells_and_control_available() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut rng = UnwrapErr(getrandom::SysRng);
    let server_config = Arc::new(russh::server::Config {
        inactivity_timeout: Some(Duration::from_secs(60)),
        keys: vec![PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap()],
        ..Default::default()
    });
    let connections = Arc::new(AtomicUsize::new(0));
    let peak_channels = Arc::new(AtomicUsize::new(0));
    let mut server = EchoServer {
        connections: Some(connections.clone()),
        peak_channels: Some(peak_channels.clone()),
        ..EchoServer::with_session_limit(1)
    };
    tokio::spawn(async move {
        let _ = server.run_on_socket(server_config, &listener).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let key_path: PathBuf = dir.path().join("id_ed25519");
    std::fs::write(&key_path, key.to_openssh(LineEnding::LF).unwrap()).unwrap();
    let config = SshConfig {
        host: "127.0.0.1".to_string(),
        port,
        user: "tester".to_string(),
        auth: SshAuth::Key {
            path: key_path,
            passphrase: None,
        },
        cols: 80,
        rows: 24,
        scrollback: 1000,
        accept_unknown_host_key: true,
        known_hosts_path: Some(dir.path().join("known_hosts")),
        known_hosts_fallback_path: None,
        inactivity_timeout: None,
        max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
        idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
    };

    let first = connect_session(config.clone())
        .await
        .expect("initial shell");
    let second = tokio::time::timeout(Duration::from_secs(10), first.control.open_shell(&config))
        .await
        .expect("second shell timed out")
        .expect("second shell on a fresh transport");
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        first.control.exec("probe", Duration::from_secs(5), 4096),
    )
    .await
    .expect("control exec timed out")
    .expect("control exec on a fresh transport");
    assert!(output.stdout_text().contains("exec-ok"));

    assert!(
        connections.load(Ordering::SeqCst) >= 3,
        "MaxSessions=1 needs dedicated transports for shells and control"
    );
    assert_eq!(
        peak_channels.load(Ordering::SeqCst),
        1,
        "the client must stop reusing a transport after the server rejects another session"
    );

    second.terminal.kill();
    first.terminal.kill();
    first.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transient_resource_shortage_retries_without_poisoning_the_transport() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut rng = UnwrapErr(getrandom::SysRng);
    let server_config = Arc::new(russh::server::Config {
        inactivity_timeout: Some(Duration::from_secs(60)),
        keys: vec![PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap()],
        ..Default::default()
    });
    let connections = Arc::new(AtomicUsize::new(0));
    let reject_next_resource = Arc::new(AtomicBool::new(false));
    let mut server = EchoServer {
        connections: Some(connections.clone()),
        reject_next_resource: Some(reject_next_resource.clone()),
        ..EchoServer::new()
    };
    tokio::spawn(async move {
        let _ = server.run_on_socket(server_config, &listener).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let key_path: PathBuf = dir.path().join("id_ed25519");
    std::fs::write(&key_path, key.to_openssh(LineEnding::LF).unwrap()).unwrap();
    let config = SshConfig {
        host: "127.0.0.1".to_string(),
        port,
        user: "tester".to_string(),
        auth: SshAuth::Key {
            path: key_path,
            passphrase: None,
        },
        cols: 80,
        rows: 24,
        scrollback: 1000,
        accept_unknown_host_key: true,
        known_hosts_path: Some(dir.path().join("known_hosts")),
        known_hosts_fallback_path: None,
        inactivity_timeout: None,
        max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
        idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
    };

    let first = connect_session(config.clone())
        .await
        .expect("initial shell");
    reject_next_resource.store(true, Ordering::SeqCst);
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        first.control.exec("probe", Duration::from_secs(4), 4096),
    )
    .await
    .expect("resource-shortage retry timed out")
    .expect("the same transport must recover after ResourceShortage");
    assert!(output.stdout_text().contains("exec-ok"));
    assert_eq!(
        connections.load(Ordering::SeqCst),
        1,
        "a transient resource shortage must not permanently retire the transport"
    );

    first.terminal.kill();
    first.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_open_retries_resource_shortage_on_the_same_transport() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut rng = UnwrapErr(getrandom::SysRng);
    let server_config = Arc::new(russh::server::Config {
        inactivity_timeout: Some(Duration::from_secs(60)),
        keys: vec![PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap()],
        ..Default::default()
    });
    let connections = Arc::new(AtomicUsize::new(0));
    let reject_next_resource = Arc::new(AtomicBool::new(true));
    let mut server = EchoServer {
        connections: Some(connections.clone()),
        reject_next_resource: Some(reject_next_resource.clone()),
        ..EchoServer::new()
    };
    tokio::spawn(async move {
        let _ = server.run_on_socket(server_config, &listener).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let key_path: PathBuf = dir.path().join("id_ed25519");
    std::fs::write(&key_path, key.to_openssh(LineEnding::LF).unwrap()).unwrap();
    let config = SshConfig {
        host: "127.0.0.1".to_string(),
        port,
        user: "tester".to_string(),
        auth: SshAuth::Key {
            path: key_path,
            passphrase: None,
        },
        cols: 80,
        rows: 24,
        scrollback: 1000,
        accept_unknown_host_key: true,
        known_hosts_path: Some(dir.path().join("known_hosts")),
        known_hosts_fallback_path: None,
        inactivity_timeout: None,
        max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
        idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
    };

    let session = tokio::time::timeout(Duration::from_secs(5), connect_session(config))
        .await
        .expect("shell open retry timed out")
        .expect("the same transport must recover after ResourceShortage");
    assert_eq!(
        connections.load(Ordering::SeqCst),
        1,
        "a rejected shell channel must not consume the transport's shell slot"
    );
    session.terminal.write_text("after-shortage\r");
    assert!(
        wait_for_terminal_text(
            &session.terminal,
            "ECHO:after-shortage",
            Duration::from_secs(5)
        )
        .await
    );

    session.terminal.kill();
    session.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_workspaces_with_100_terminals_reconnect_after_server_restart() {
    tokio::time::timeout(Duration::from_secs(120), async {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut rng = UnwrapErr(getrandom::SysRng);
        let server_config = Arc::new(russh::server::Config {
            inactivity_timeout: Some(Duration::from_secs(60)),
            keys: vec![PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap()],
            ..Default::default()
        });

        let dir = tempfile::tempdir().unwrap();
        let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
        let key_path = dir.path().join("id_ed25519");
        std::fs::write(&key_path, key.to_openssh(LineEnding::LF).unwrap()).unwrap();
        let config = SshConfig {
            host: "127.0.0.1".to_string(),
            port,
            user: "tester".to_string(),
            auth: SshAuth::Key {
                path: key_path,
                passphrase: None,
            },
            cols: 80,
            rows: 24,
            scrollback: 1000,
            accept_unknown_host_key: true,
            known_hosts_path: Some(dir.path().join("known_hosts")),
            known_hosts_fallback_path: None,
            inactivity_timeout: None,
            max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
            idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
        };

        let running = RunningEchoServer::start(listener, server_config.clone()).await;
        let first = connect_session(config.clone())
            .await
            .expect("initial SSH connect");
        let first_control = first.control.clone();
        let original = open_four_workspaces_with_100_panes_eagerly(first, &config).await;
        assert_eq!(original.len(), RECONNECT_TOTAL_PANES);
        assert_eq!(
            running.connections.load(Ordering::SeqCst),
            100,
            "100 shells must use one transport each by default"
        );
        assert!(
            running.peak_channels.load(Ordering::SeqCst) <= 10,
            "every transport must respect the SSH session limit"
        );

        let listener = running.stop().await;
        assert!(
            wait_until_disconnected(&first_control, Duration::from_secs(10)).await,
            "the client did not observe the server disconnect"
        );
        for pane in original {
            pane.terminal.kill();
        }
        first_control.shutdown().await;

        let running = RunningEchoServer::start(listener, server_config).await;
        let reconnected = connect_session(config.clone())
            .await
            .expect("reconnect after the server restarted");
        let reconnected_control = reconnected.control.clone();
        let restored = open_four_workspaces_with_100_panes_eagerly(reconnected, &config).await;
        assert_eq!(restored.len(), RECONNECT_TOTAL_PANES);
        assert_eq!(
            running.connections.load(Ordering::SeqCst),
            100,
            "reconnecting 100 shells must use one transport each by default"
        );
        assert!(
            running.peak_channels.load(Ordering::SeqCst) <= 10,
            "every reconnected transport must respect the SSH session limit"
        );

        for pane in restored {
            pane.terminal.kill();
        }
        reconnected_control.shutdown().await;
        let _listener = running.stop().await;
    })
    .await
    .expect("100-terminal reconnect scenario timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_agent_attributes_a_process_from_the_remote_ps() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let mut rng = UnwrapErr(getrandom::SysRng);
    let server_config = Arc::new(russh::server::Config {
        inactivity_timeout: Some(Duration::from_secs(60)),
        keys: vec![PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap()],
        ..Default::default()
    });
    let mut server = EchoServer {
        synthetic_ps: true,
        ..EchoServer::new()
    };
    tokio::spawn(async move {
        let _ = server.run_on_socket(server_config, &listener).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let key_path: PathBuf = dir.path().join("id_ed25519");
    std::fs::write(&key_path, key.to_openssh(LineEnding::LF).unwrap()).unwrap();

    let session = connect_session(SshConfig {
        host: "127.0.0.1".to_string(),
        port,
        user: "tester".to_string(),
        auth: SshAuth::Key {
            path: key_path,
            passphrase: None,
        },
        cols: 80,
        rows: 24,
        scrollback: 1000,
        accept_unknown_host_key: true,
        known_hosts_path: Some(dir.path().join("known_hosts")),
        known_hosts_fallback_path: None,
        inactivity_timeout: None,
        max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
        idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
    })
    .await
    .expect("ssh connect");

    let anchor = ShellAnchor {
        pid: 150,
        started_at: "Sun Dec 14 14:02:50 2026".to_string(),
        session: 150,
        tty: "pts/1".to_string(),
    };
    let probe = session
        .control
        .probe_agent(
            Some(&anchor),
            &cob_agent::resolve_registry(&[], &[]),
            Duration::from_secs(5),
            64 * 1024,
        )
        .await;
    let cob_agent::ProcessProbe::Snapshot(Some(found)) = probe else {
        panic!("the synthetic ps snapshot was not attributed: {probe:?}");
    };
    assert_eq!(found.agent.id, "claude");
    assert_eq!(found.pid, 300, "the agent under the login shell wins");
    assert_eq!(found.kind, cob_agent::ProcessMatchKind::Direct);
    let _ = session.terminal;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_shell_opens_fast_and_recovers_identity_async() {
    let (first, config, _dir) = spawn_and_connect(
        EchoServer {
            dynamic_shells: true,
            ..EchoServer::new()
        },
        |_| {},
    )
    .await;
    let registry = cob_agent::resolve_registry(&[], &[]);

    let started = std::time::Instant::now();
    let second = first
        .control
        .open_shell(&config)
        .await
        .expect("second plain shell");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "opening a plain shell must not wait for an anchor bootstrap timeout"
    );

    for shell in [&first, &second] {
        let observation = shell
            .control
            .probe_processes_for_shell(
                &shell.link,
                None,
                &registry,
                Duration::from_secs(5),
                64 * 1024,
            )
            .await
            .expect("single-shell process snapshot");
        assert_eq!(
            observation
                .agent
                .as_ref()
                .map(|found| found.agent.id.as_str()),
            Some("claude")
        );
        let identity = observation.shell_identity.expect("shell identity");
        assert_eq!(identity.pid, 151);
        assert_eq!(identity.tty, "pts/1");
    }

    second.terminal.kill();
    first.terminal.kill();
    first.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anchorless_shell_probes_its_own_transport_when_it_is_the_only_pane() {
    let (session, _config, _dir) = spawn_and_connect(
        EchoServer {
            dynamic_shells: true,
            ..EchoServer::new()
        },
        |_| {},
    )
    .await;
    let registry = cob_agent::resolve_registry(&[], &[]);
    let observation = session
        .control
        .probe_processes_for_shell(
            &session.link,
            None,
            &registry,
            Duration::from_secs(5),
            64 * 1024,
        )
        .await
        .expect("single-pane connection snapshot must not need an anchor");
    assert_eq!(
        observation
            .agent
            .as_ref()
            .map(|found| found.agent.id.as_str()),
        Some("claude")
    );
    let identity = observation.shell_identity.expect("shell identity");
    assert_eq!(identity.pid, 151);
    assert_eq!(identity.tty, "pts/1");

    session.terminal.kill();
    session.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anchorless_transport_is_not_reused_for_a_later_shell() {
    let connections = Arc::new(AtomicUsize::new(0));
    let server = EchoServer {
        connections: Some(connections.clone()),
        ..EchoServer::new()
    };
    let (first, config, _dir) = spawn_and_connect(server, |_| {}).await;
    assert_eq!(connections.load(Ordering::SeqCst), 1);
    first.terminal.kill();

    let second = first
        .control
        .open_shell(&config)
        .await
        .expect("a later shell must authenticate a fresh transport");
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "an anchorless transport must not be reused for another shell"
    );

    second.terminal.kill();
    first.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cwd_probe_executes_identity_markers_and_rejects_a_changed_shell() {
    let (session, _dir) = local_session(EchoServer {
        synthetic_ps: true,
        ..EchoServer::new()
    })
    .await;
    let anchor = ShellAnchor {
        pid: 150,
        started_at: "Sun Dec 14 14:02:50 2026".to_string(),
        session: 150,
        tty: "pts/1".to_string(),
    };

    let stable = session
        .control
        .probe_shell_cwd(Some(&anchor), Duration::from_secs(5), 64 * 1024)
        .await;
    assert_eq!(stable.as_deref(), Some("/srv/app"));

    let changed = session
        .control
        .probe_shell_cwd(Some(&anchor), Duration::from_secs(5), 64 * 1024)
        .await;
    assert_eq!(
        changed, None,
        "a shell start-time change after the cwd read must reject the result"
    );

    session.terminal.kill();
    session.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_shell_open_does_not_wait_for_an_anchor_timeout() {
    let (session, _dir) =
        tokio::time::timeout(Duration::from_secs(4), local_session(EchoServer::new()))
            .await
            .expect("opening a plain shell must not wait for an anchor timeout");

    session.terminal.kill();
    session.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_shell_opens_do_not_serialize_authentication() {
    let connections = Arc::new(AtomicUsize::new(0));
    let auth_probe = Arc::new(AuthProbe::default());
    let server = EchoServer {
        connections: Some(connections.clone()),
        auth_delay: Some(Duration::from_millis(250)),
        auth_probe: Some(auth_probe.clone()),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = initial.control.clone();

    let mut opens = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let control = control.clone();
        let config = config.clone();
        opens.spawn(async move { control.open_shell(&config).await });
    }
    let mut shells = vec![initial];
    while let Some(result) = opens.join_next().await {
        shells.push(
            result
                .expect("shell open task panicked")
                .expect("concurrent shell open failed"),
        );
    }

    assert_eq!(connections.load(Ordering::SeqCst), 7);
    let peak = auth_probe.peak.load(Ordering::SeqCst);
    assert!(
        peak >= 2,
        "overflow shell authentication was serialized (peak in-flight auths: {peak})"
    );
    kill_and_shutdown(&control, shells).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_shell_opens_respect_the_transport_limit() {
    let connections = Arc::new(AtomicUsize::new(0));
    let server = EchoServer {
        connections: Some(connections.clone()),
        auth_delay: Some(Duration::from_millis(200)),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |config| {
        config.max_transports = 2;
    })
    .await;
    let control = initial.control.clone();

    let mut opens = tokio::task::JoinSet::new();
    for _ in 0..3 {
        let control = control.clone();
        let config = config.clone();
        opens.spawn(async move { control.open_shell(&config).await });
    }
    let mut shells = vec![initial];
    let mut successes = 0;
    let mut limit_errors = 0;
    while let Some(result) = opens.join_next().await {
        match result.expect("shell open task panicked") {
            Ok(shell) => {
                successes += 1;
                shells.push(shell);
            }
            Err(error) => {
                assert!(
                    format!("{error:#}").contains("transport limit"),
                    "unexpected error: {error:#}"
                );
                limit_errors += 1;
            }
        }
    }

    assert_eq!(successes, 1);
    assert_eq!(limit_errors, 2);
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "concurrent opens must not overshoot max_transports"
    );
    kill_and_shutdown(&control, shells).await;
}

async fn kill_and_shutdown(control: &cob_ssh::SshControl, shells: Vec<SshSession>) {
    for shell in shells {
        shell.terminal.kill();
    }
    let _ = tokio::time::timeout(Duration::from_secs(3), control.shutdown()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_open_grows_a_transport_after_connect_failed_rejection() {
    let connections = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(Mutex::new(HashSet::new()));
    let server = EchoServer {
        connections: Some(connections.clone()),
        fail_channel_connections: Some(failed.clone()),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = initial.control.clone();
    failed
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(0);

    let second = tokio::time::timeout(Duration::from_secs(5), control.open_shell(&config))
        .await
        .expect("shell open timed out")
        .expect("a ConnectFailed rejection must fall back to a fresh transport");
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "the rejected transport must not be reused for the shell"
    );

    second.terminal.kill();
    initial.terminal.kill();
    control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn falls_back_to_a_healthy_transport_after_the_first_link_refuses_a_channel() {
    let connections = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(Mutex::new(HashSet::new()));
    let server = EchoServer {
        connections: Some(connections.clone()),
        fail_channel_connections: Some(failed.clone()),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = initial.control.clone();
    let mut shells = vec![initial];
    // The second shell grows a second transport with the default fan-out.
    shells.push(control.open_shell(&config).await.expect("second link"));
    assert_eq!(connections.load(Ordering::SeqCst), 2);
    failed
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(0);

    let output = control
        .exec("probe", Duration::from_secs(5), 4096)
        .await
        .expect("the healthy second link must carry the exec");
    assert_eq!(output.exit_status, Some(0));
    assert!(output.stdout_text().contains("exec-ok"));
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "falling back must reuse the healthy transport"
    );

    kill_and_shutdown(&control, shells).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_half_open_link_times_out_and_is_skipped_for_a_healthy_transport() {
    let connections = Arc::new(AtomicUsize::new(0));
    let hung = Arc::new(Mutex::new(HashSet::new()));
    let server = EchoServer {
        connections: Some(connections.clone()),
        hang_channel_connections: Some(hung.clone()),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = initial.control.clone();
    let mut shells = vec![initial];
    shells.push(control.open_shell(&config).await.expect("second link"));
    assert_eq!(connections.load(Ordering::SeqCst), 2);
    hung.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(0);

    // A short caller deadline must time out without marking the link
    // unhealthy; only the link's own probe timeout may poison it.
    let short = control
        .exec("probe", Duration::from_millis(500), 4096)
        .await
        .err()
        .expect("the half-open link must time out the short caller deadline");
    assert!(
        format!("{short:#}").contains("timed out"),
        "unexpected short-timeout error: {short:#}"
    );
    assert_eq!(
        control.connection_state().await,
        cob_ssh::ConnectionState::Healthy,
        "a caller deadline must not mark a healthy link unhealthy"
    );

    let started = tokio::time::Instant::now();
    let output = control
        .exec("probe", Duration::from_secs(8), 4096)
        .await
        .expect("the healthy link must answer after the half-open link times out");
    let elapsed = started.elapsed();
    assert_eq!(output.exit_status, Some(0));
    assert!(output.stdout_text().contains("exec-ok"));
    assert!(
        elapsed < Duration::from_secs(7),
        "the half-open link consumed the caller deadline: {elapsed:?}"
    );
    assert_eq!(
        control.connection_state().await,
        cob_ssh::ConnectionState::Degraded,
        "an unhealthy link must be reported as degraded while one link survives"
    );
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "the timeout must mark the link unhealthy instead of authenticating again"
    );

    let started = tokio::time::Instant::now();
    let output = control
        .exec("probe", Duration::from_secs(5), 4096)
        .await
        .expect("later calls skip the unhealthy link");
    assert!(output.stdout_text().contains("exec-ok"));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "an unhealthy link must not be tried first again"
    );
    assert_eq!(connections.load(Ordering::SeqCst), 2);

    kill_and_shutdown(&control, shells).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_transports_beyond_the_first_shrink() {
    let active = Arc::new(AtomicUsize::new(0));
    let connections = Arc::new(AtomicUsize::new(0));
    let server = EchoServer {
        connections: Some(connections.clone()),
        active_connections: Some(active.clone()),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |config| {
        config.idle_transport_timeout = Duration::from_millis(150);
    })
    .await;
    let control = initial.control.clone();
    let mut shells = vec![initial];
    shells.push(control.open_shell(&config).await.expect("second link"));
    assert_eq!(connections.load(Ordering::SeqCst), 2);
    assert_eq!(active.load(Ordering::SeqCst), 2);

    for shell in shells.drain(..) {
        shell.terminal.kill();
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while active.load(Ordering::SeqCst) > 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        active.load(Ordering::SeqCst),
        1,
        "idle overflow transports must close and leave one live transport"
    );
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "shrinking must not authenticate replacements"
    );
    control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn max_transports_bounds_pool_growth() {
    let connections = Arc::new(AtomicUsize::new(0));
    let server = EchoServer {
        connections: Some(connections.clone()),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |config| {
        config.max_transports = 1;
    })
    .await;
    let control = initial.control.clone();
    let shells = vec![initial];
    let error = control
        .open_shell(&config)
        .await
        .err()
        .expect("the transport cap must reject another transport");
    assert!(
        format!("{error:#}").contains("transport limit"),
        "unexpected error: {error:#}"
    );
    assert_eq!(
        connections.load(Ordering::SeqCst),
        1,
        "the capped pool must not authenticate another transport"
    );
    kill_and_shutdown(&control, shells).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_overflow_authentication_backs_off_and_recovers() {
    let connections = Arc::new(AtomicUsize::new(0));
    let reject_auth = Arc::new(AtomicBool::new(false));
    let server = EchoServer {
        connections: Some(connections.clone()),
        reject_auth: Some(reject_auth.clone()),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = initial.control.clone();
    let mut shells = vec![initial];
    reject_auth.store(true, Ordering::SeqCst);
    let error = control
        .open_shell(&config)
        .await
        .err()
        .expect("the rejected overflow authentication must fail");
    let message = format!("{error:#}");
    assert_eq!(connections.load(Ordering::SeqCst), 2, "{message}");

    let error = control
        .open_shell(&config)
        .await
        .err()
        .expect("the backoff window must reject an immediate retry");
    assert!(
        format!("{error:#}").contains("backing off"),
        "unexpected error: {error:#}"
    );
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "a backed-off retry must not start another authentication"
    );

    reject_auth.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let recovered = control
        .open_shell(&config)
        .await
        .expect("authentication recovers after the backoff window");
    assert_eq!(connections.load(Ordering::SeqCst), 3);
    shells.push(recovered);
    kill_and_shutdown(&control, shells).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_all_unhealthy_pool_reports_down_and_is_not_connected() {
    let connections = Arc::new(AtomicUsize::new(0));
    let hung = Arc::new(Mutex::new(HashSet::new()));
    let server = EchoServer {
        connections: Some(connections.clone()),
        hang_channel_connections: Some(hung.clone()),
        ..EchoServer::new()
    };
    let (initial, _config, _dir) = spawn_and_connect(server, |config| {
        config.max_transports = 1;
    })
    .await;
    let control = initial.control.clone();
    hung.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(0);
    let error = control
        .exec("probe", Duration::from_secs(4), 4096)
        .await
        .err()
        .expect("the only link is half-open");
    assert!(
        format!("{error:#}").contains("transport limit")
            || format!("{error:#}").contains("timed out"),
        "unexpected error: {error:#}"
    );
    assert_eq!(
        control.connection_state().await,
        cob_ssh::ConnectionState::Down,
        "a pool with only unhealthy links must be Down"
    );
    assert!(!control.is_connected_now());
    assert!(!control.is_connected().await);
    assert_eq!(connections.load(Ordering::SeqCst), 1);
    initial.terminal.kill();
    control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reaper_keeps_the_last_unhealthy_link_so_the_pool_can_regrow() {
    let hung = Arc::new(Mutex::new(HashSet::new()));
    let server = EchoServer {
        hang_channel_connections: Some(hung.clone()),
        ..EchoServer::new()
    };
    let (initial, _config, _dir) = spawn_and_connect(server, |config| {
        config.max_transports = 2;
        config.idle_transport_timeout = Duration::from_millis(100);
    })
    .await;
    let control = initial.control.clone();
    hung.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(0);
    // Marks the only link unhealthy; the replacement (connection 1) works.
    let _ = control.exec("probe", Duration::from_secs(4), 4096).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    control
        .exec("probe", Duration::from_secs(4), 4096)
        .await
        .expect("the pool regrows after the unhealthy link is reaped");
    initial.terminal.kill();
    control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_exec_keeps_its_transport_from_idle_reaping() {
    let active = Arc::new(AtomicUsize::new(0));
    let connections = Arc::new(AtomicUsize::new(0));
    let server = EchoServer {
        connections: Some(connections.clone()),
        active_connections: Some(active.clone()),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |config| {
        config.idle_transport_timeout = Duration::from_millis(200);
    })
    .await;
    let control = initial.control.clone();
    let mut shells = vec![initial];
    let link_one_shell = control.open_shell(&config).await.expect("second link");
    assert_eq!(active.load(Ordering::SeqCst), 2);

    // Keep only the shell on link 1; link 0 has no channels and becomes the
    // idle transport that the reaper targets.
    for shell in shells.drain(..) {
        shell.terminal.kill();
    }
    tokio::time::sleep(Duration::from_millis(40)).await;

    let output = control
        .exec("slow-ok", Duration::from_secs(3), 1024)
        .await
        .expect("long exec on the idle-looking link");
    assert!(output.stdout_text().contains("slow-ok"));
    assert_eq!(
        active.load(Ordering::SeqCst),
        2,
        "the transport carrying the running exec must not be reaped"
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while active.load(Ordering::SeqCst) > 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(
        active.load(Ordering::SeqCst),
        1,
        "the now-idle transport must be reaped after the exec lease drops"
    );
    kill_and_shutdown(&control, vec![link_one_shell]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exec_cancellable_interrupts_a_pending_exec_request() {
    let exec_requests = Arc::new(AtomicUsize::new(0));
    let hang_exec_requests = Arc::new(AtomicBool::new(true));
    let server = EchoServer {
        exec_requests: Some(exec_requests.clone()),
        hang_exec_requests: Some(hang_exec_requests.clone()),
        ..EchoServer::new()
    };
    let (session, _config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = session.control.clone();
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_probe: cob_ssh::ExecCancel = Arc::new({
        let cancelled = cancelled.clone();
        move || cancelled.load(Ordering::SeqCst)
    });
    let exec_control = control.clone();
    let task = tokio::spawn(async move {
        exec_control
            .exec_cancellable(
                "hang-exec",
                Duration::from_secs(5),
                1024,
                Some(cancel_probe),
            )
            .await
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while exec_requests.load(Ordering::SeqCst) == 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        exec_requests.load(Ordering::SeqCst) > 0,
        "server did not receive the exec request"
    );

    cancelled.store(true, Ordering::SeqCst);
    let output = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("exec cancellation must not wait for the command timeout")
        .expect("exec task panicked")
        .expect("exec cancellation returned an error");
    assert!(output.cancelled);

    hang_exec_requests.store(false, Ordering::SeqCst);
    kill_and_shutdown(&control, vec![session]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unbounded_exec_completes_and_cancels_a_running_command() {
    let exec_requests = Arc::new(AtomicUsize::new(0));
    let server = EchoServer {
        exec_requests: Some(exec_requests.clone()),
        ..EchoServer::new()
    };
    let (session, _config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = session.control.clone();

    let output = control
        .exec_unbounded("slow-ok", 1024, None)
        .await
        .expect("unbounded exec returned an error");
    assert!(output.stdout_text().contains("slow-ok"));
    assert_eq!(output.exit_status, Some(0));
    assert!(!output.timed_out);

    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel: cob_ssh::ExecCancel = Arc::new({
        let cancelled = cancelled.clone();
        move || cancelled.load(Ordering::SeqCst)
    });
    let exec_control = control.clone();
    let task = tokio::spawn(async move {
        exec_control
            .exec_unbounded("slow-ok", 1024, Some(cancel))
            .await
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while exec_requests.load(Ordering::SeqCst) < 2 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        exec_requests.load(Ordering::SeqCst) >= 2,
        "server did not receive the second exec request"
    );
    cancelled.store(true, Ordering::SeqCst);
    let output = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("cancelling a running unbounded exec must not wait for the command")
        .expect("exec task panicked")
        .expect("cancellation returned an error");
    assert!(output.cancelled);

    kill_and_shutdown(&control, vec![session]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unhealthy_link_fails_existing_shells_and_reaps_transport() {
    let active = Arc::new(AtomicUsize::new(0));
    let connections = Arc::new(AtomicUsize::new(0));
    let hung = Arc::new(Mutex::new(HashSet::new()));
    let server = EchoServer {
        connections: Some(connections.clone()),
        active_connections: Some(active.clone()),
        hang_channel_connections: Some(hung.clone()),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |config| {
        config.idle_transport_timeout = Duration::from_millis(150);
    })
    .await;
    let control = initial.control.clone();
    let mut shells = vec![initial];
    let healthy_shell = control.open_shell(&config).await.expect("second link");
    assert_eq!(active.load(Ordering::SeqCst), 2);
    hung.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(0);

    // The probe on half-open link 0 times out, marks that link unhealthy and
    // succeeds on link 1. Existing shells on link 0 must fail immediately
    // instead of staying pinned to the broken transport.
    let output = control
        .exec("probe", Duration::from_secs(5), 4096)
        .await
        .expect("the healthy second link answers");
    assert!(output.stdout_text().contains("exec-ok"));
    for shell in &shells {
        assert!(
            wait_for_terminal_exit(&shell.terminal, Duration::from_secs(1)).await,
            "a shell on the unhealthy link must fail fast"
        );
    }
    assert!(!healthy_shell.terminal.meta().status.is_terminal());
    healthy_shell.terminal.write_text("healthy-after\r");
    assert!(
        wait_for_terminal_text(
            &healthy_shell.terminal,
            "ECHO:healthy-after",
            Duration::from_secs(5)
        )
        .await,
        "the healthy shell on the other transport must stay interactive"
    );

    // Once the failed shells release their leases, the idle unhealthy link is
    // reaped and only the healthy transport remains.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while active.load(Ordering::SeqCst) > 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(active.load(Ordering::SeqCst), 1);
    assert_eq!(
        control.connection_state().await,
        cob_ssh::ConnectionState::Healthy
    );
    shells.push(healthy_shell);
    kill_and_shutdown(&control, shells).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_sftp_subsystem_closes_its_channel() {
    let active_channels = Arc::new(AtomicUsize::new(0));
    let server = EchoServer {
        active_channels: Some(active_channels.clone()),
        ..EchoServer::new()
    };
    let (session, _config, _dir) = spawn_and_connect(server, |_| {}).await;
    assert_eq!(
        active_channels.load(Ordering::SeqCst),
        1,
        "the initial shell channel must be the only open channel"
    );

    let error = match session.control.sftp().await {
        Ok(_) => panic!("the test server refuses SFTP"),
        Err(error) => error,
    };
    assert!(
        format!("{error:#}").contains("server refused the SFTP subsystem"),
        "unexpected SFTP error: {error:#}"
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while active_channels.load(Ordering::SeqCst) != 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        active_channels.load(Ordering::SeqCst),
        1,
        "a refused SFTP subsystem must close its session channel"
    );
    session.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_channel_limit_fails_clearly_and_frees_capacity_when_a_shell_closes() {
    let connections = Arc::new(AtomicUsize::new(0));
    let active_connections = Arc::new(AtomicUsize::new(0));
    let active_channels = Arc::new(AtomicUsize::new(0));
    let server = EchoServer {
        connections: Some(connections.clone()),
        active_connections: Some(active_connections.clone()),
        active_channels: Some(active_channels.clone()),
        max_channels: Some(2),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = initial.control.clone();
    let mut shells = vec![initial];
    let second = control
        .open_shell(&config)
        .await
        .expect("second shell within the server channel limit");
    assert_eq!(active_channels.load(Ordering::SeqCst), 2);

    let started = tokio::time::Instant::now();
    let error = match tokio::time::timeout(Duration::from_secs(5), control.open_shell(&config))
        .await
        .expect("the server limit must fail promptly instead of hanging")
    {
        Ok(_) => panic!("the server channel limit must reject the third shell"),
        Err(error) => error,
    };
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(
        cob_ssh::server_limit_error(&error).is_some(),
        "expected a server-limit error, got: {error:#}"
    );
    assert!(
        format!("{error:#}").contains("SSH server limit"),
        "unexpected error: {error:#}"
    );

    // Closing the old pane closes its shell channel and leaves a single-use
    // transport idle; opening the replacement reclaims that idle transport
    // before growing, instead of waiting for the 30 s idle sweep.
    second.terminal.kill();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while (active_channels.load(Ordering::SeqCst) != 1
        || active_connections.load(Ordering::SeqCst) != 2)
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        active_channels.load(Ordering::SeqCst),
        1,
        "closing the old pane must close its shell channel"
    );
    assert_eq!(
        active_connections.load(Ordering::SeqCst),
        2,
        "the closed pane's transport stays pooled until the next shell open"
    );

    let replaced = tokio::time::Instant::now();
    let replacement = control
        .open_shell(&config)
        .await
        .expect("a new shell must open after the old pane freed server capacity");
    assert!(
        replaced.elapsed() < Duration::from_secs(3),
        "reclaiming the closed pane's transport must not wait for the idle sweep"
    );
    shells.push(replacement);
    assert_eq!(active_channels.load(Ordering::SeqCst), 2);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while active_connections.load(Ordering::SeqCst) != 2 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        active_connections.load(Ordering::SeqCst),
        2,
        "opening the replacement must retire the closed pane's idle transport instead of keeping it until the idle sweep"
    );
    kill_and_shutdown(&control, shells).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persistent_resource_shortage_reports_a_server_limit_promptly() {
    let always_reject = Arc::new(AtomicBool::new(false));
    let server = EchoServer {
        always_reject_resource: Some(always_reject.clone()),
        ..EchoServer::new()
    };
    let (initial, _config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = initial.control.clone();
    always_reject.store(true, Ordering::SeqCst);

    let started = tokio::time::Instant::now();
    let error = tokio::time::timeout(
        Duration::from_secs(4),
        control.exec("probe", Duration::from_secs(10), 4096),
    )
    .await
    .expect("a persistent ResourceShortage must not wait for the full exec timeout")
    .expect_err("the resource shortage must fail");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "resource shortage took too long: {:?}",
        started.elapsed()
    );
    assert!(
        cob_ssh::server_limit_error(&error).is_some(),
        "expected a server-limit error, got: {error:#}"
    );
    initial.terminal.kill();
    control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn channel_open_timeout_on_a_new_transport_reports_a_server_limit() {
    let hung = Arc::new(Mutex::new(HashSet::new()));
    hung.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(1);
    let server = EchoServer {
        hang_channel_connections: Some(hung),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = initial.control.clone();

    let error = match tokio::time::timeout(Duration::from_secs(8), control.open_shell(&config))
        .await
        .expect("a hung channel open must not wait for the 60 s shell-open deadline")
    {
        Ok(_) => panic!("the hung channel open must fail"),
        Err(error) => error,
    };
    assert!(
        cob_ssh::server_limit_error(&error).is_some(),
        "expected a server-limit error, got: {error:#}"
    );
    initial.terminal.kill();
    control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_last_closed_shell_transport_is_replaced_on_the_next_shell_open() {
    let connections = Arc::new(AtomicUsize::new(0));
    let active_connections = Arc::new(AtomicUsize::new(0));
    let active_channels = Arc::new(AtomicUsize::new(0));
    let server = EchoServer {
        connections: Some(connections.clone()),
        active_connections: Some(active_connections.clone()),
        active_channels: Some(active_channels.clone()),
        ..EchoServer::new()
    };
    let (initial, config, _dir) = spawn_and_connect(server, |_| {}).await;
    let control = initial.control.clone();
    initial.terminal.kill();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while active_channels.load(Ordering::SeqCst) != 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        active_channels.load(Ordering::SeqCst),
        0,
        "the closed shell channel must leave the server"
    );
    // Let the terminal task drop its channel lease after the close request.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let replacement = control
        .open_shell(&config)
        .await
        .expect("a replacement shell must open after the only pane closes");
    assert_eq!(
        connections.load(Ordering::SeqCst),
        2,
        "the replacement must authenticate a fresh transport"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while active_connections.load(Ordering::SeqCst) != 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        active_connections.load(Ordering::SeqCst),
        1,
        "the idle single-use transport must be retired before the replacement connects"
    );
    replacement.terminal.kill();
    control.shutdown().await;
}
