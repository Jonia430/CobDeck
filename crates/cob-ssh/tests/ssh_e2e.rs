//! End-to-end SSH test against an in-process russh server.
//!
//! It exercises the real path: TCP, host-key trust, public-key auth, session
//! channel, PTY request, shell request, byte forwarding, and the session actor.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use cob_ssh::{SshAuth, SshConfig, SshSession, connect, connect_session};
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

struct EchoServer {
    /// Answer `PS_COMMAND` with [`SYNTHETIC_PS`] instead of the exec stub.
    synthetic_ps: bool,
    /// Return the anchor failure record instead of a valid shell identity.
    fail_anchor: bool,
    /// Per-connection session limit, matching OpenSSH's `MaxSessions`.
    max_sessions: usize,
    connections: Option<Arc<AtomicUsize>>,
    peak_channels: Option<Arc<AtomicUsize>>,
    reject_next_resource: Option<Arc<AtomicBool>>,
}

impl EchoServer {
    fn new() -> Self {
        Self {
            synthetic_ps: false,
            fail_anchor: false,
            max_sessions: usize::MAX,
            connections: None,
            peak_channels: None,
            reject_next_resource: None,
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
        EchoHandler {
            synthetic_ps: self.synthetic_ps,
            fail_anchor: self.fail_anchor,
            max_sessions: self.max_sessions,
            peak_channels: self.peak_channels.clone(),
            reject_next_resource: self.reject_next_resource.clone(),
            open_channels: 0,
            next_shell_pid: 150,
            last_anchor_pid: None,
            cwd_probes: 0,
        }
    }
}

struct EchoHandler {
    synthetic_ps: bool,
    fail_anchor: bool,
    max_sessions: usize,
    peak_channels: Option<Arc<AtomicUsize>>,
    reject_next_resource: Option<Arc<AtomicBool>>,
    open_channels: usize,
    next_shell_pid: u32,
    last_anchor_pid: Option<u32>,
    cwd_probes: u32,
}

impl ServerHandler for EchoHandler {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: &russh::keys::ssh_key::PublicKey,
    ) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        if self
            .reject_next_resource
            .as_ref()
            .is_some_and(|reject| reject.swap(false, Ordering::SeqCst))
        {
            reply.reject(ChannelOpenFailure::ResourceShortage).await;
            return Ok(());
        }
        if self.open_channels >= self.max_sessions {
            reply
                .reject(ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }
        self.open_channels += 1;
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
        self.open_channels = self.open_channels.saturating_sub(1);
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
        session.channel_success(channel)?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        command: &[u8],
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        let command = String::from_utf8_lossy(command);
        if let Some((_, anchor)) = command.rsplit_once("COBDECK_SHELL_ANCHOR:")
            && let Some((token, _)) = anchor.split_once(":%s")
        {
            let pid = self.next_shell_pid;
            self.next_shell_pid += 10;
            if self.fail_anchor {
                session.data(
                    channel,
                    format!("\x1eCOBDECK_SHELL_ANCHOR_FAIL:{token}\x1f").into_bytes(),
                )?;
                session.exit_status_request(channel, 1)?;
                session.eof(channel)?;
                session.close(channel)?;
                return Ok(());
            }
            self.last_anchor_pid = Some(pid);
            let marker = format!(
                "anchor-before\r\n\x1eCOBDECK_SHELL_ANCHOR:{token}:{pid}\t{}\t{pid}\t{}\x1fanchor-after\r\n",
                synthetic_start(pid),
                synthetic_tty(pid)
            );
            session.data(channel, marker.into_bytes())?;
            return Ok(());
        }
        if let (Some(before_token), Some(after_token)) = (
            command_marker_token(&command, "COBDECK_CWD_BEFORE:"),
            command_marker_token(&command, "COBDECK_CWD_AFTER:"),
        ) && let Some(pid) = self.last_anchor_pid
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
        // Match the probe by its column list rather than by a specific `ps`
        // flag form, so adding fallbacks to `PS_COMMAND` does not break the
        // synthetic server.
        let is_probe = command.contains("pid,ppid,args");
        let stdout: &[u8] = if self.synthetic_ps && is_probe {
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
        let reply = format!("ECHO:{}\r\n", text.trim_end());
        session.data(channel, reply.into_bytes())?;
        Ok(())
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
    })
    .await
    .expect("ssh connect");
    (session, dir)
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

async fn open_four_workspaces_with_100_panes_on_demand(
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
    };
    let session = connect_session(config.clone()).await.expect("ssh connect");

    // The initial shell fills one slot on the first transport. Asking for more
    // than one link's shell budget must transparently authenticate a second
    // transport and keep opening panes.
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
        2,
        "eleven shells must use two transports instead of authenticating one per concurrent restore"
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
            session.anchor.as_ref(),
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
    };

    let first = connect_session(config.clone())
        .await
        .expect("initial shell");
    reject_next_resource.store(true, Ordering::SeqCst);
    let second = tokio::time::timeout(Duration::from_secs(5), first.control.open_shell(&config))
        .await
        .expect("resource-shortage retry timed out")
        .expect("the same transport must recover after ResourceShortage");
    assert_eq!(
        connections.load(Ordering::SeqCst),
        1,
        "a transient resource shortage must not permanently retire the transport"
    );

    second.terminal.kill();
    first.terminal.kill();
    first.control.shutdown().await;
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
        };

        let running = RunningEchoServer::start(listener, server_config.clone()).await;
        let first = connect_session(config.clone())
            .await
            .expect("initial SSH connect");
        let first_control = first.control.clone();
        let original = open_four_workspaces_with_100_panes_on_demand(first, &config).await;
        assert_eq!(original.len(), RECONNECT_TOTAL_PANES);
        assert_eq!(
            running.connections.load(Ordering::SeqCst),
            13,
            "100 shells must spread across 13 transports with eight shells each"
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
        let restored = open_four_workspaces_with_100_panes_on_demand(reconnected, &config).await;
        assert_eq!(restored.len(), RECONNECT_TOTAL_PANES);
        assert_eq!(
            running.connections.load(Ordering::SeqCst),
            13,
            "reconnecting 100 shells must use the same bounded transport fan-out"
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
    })
    .await
    .expect("ssh connect");

    let probe = session
        .control
        .probe_agent(
            session.anchor.as_ref(),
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
async fn shared_shells_keep_anchors_agents_and_markers_isolated() {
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
    };

    let first = connect_session(config.clone()).await.expect("ssh connect");
    let second = first
        .control
        .open_shell(&config)
        .await
        .expect("second shared shell");
    let first_anchor = first.anchor.clone().expect("first shell anchor");
    let second_anchor = second.anchor.clone().expect("second shell anchor");
    assert_ne!(first_anchor.pid, second_anchor.pid);

    assert!(
        wait_for_terminal_text(&first.terminal, "anchor-after", Duration::from_secs(5)).await,
        "surrounding shell output must be preserved"
    );
    assert!(
        wait_for_terminal_text(&second.terminal, "anchor-after", Duration::from_secs(5)).await,
        "second shell output must be preserved"
    );
    for terminal in [&first.terminal, &second.terminal] {
        if let Some(frame) = terminal.frames().peek() {
            assert!(
                !frame.visible_text().contains("COBDECK_SHELL_ANCHOR"),
                "anchor control bytes leaked into the terminal"
            );
        }
    }

    let registry = cob_agent::resolve_registry(&[], &[]);
    let first_probe = first
        .control
        .probe_processes(
            Some(&first_anchor),
            &registry,
            Duration::from_secs(5),
            64 * 1024,
        )
        .await
        .expect("first anchored process snapshot");
    let second_probe = first
        .control
        .probe_processes(
            Some(&second_anchor),
            &registry,
            Duration::from_secs(5),
            64 * 1024,
        )
        .await
        .expect("second anchored process snapshot");
    assert_eq!(
        first_probe
            .agent
            .as_ref()
            .map(|found| found.agent.id.as_str()),
        Some("claude")
    );
    assert_eq!(
        second_probe
            .agent
            .as_ref()
            .map(|found| found.agent.id.as_str()),
        Some("codex")
    );
    assert_eq!(first_probe.running_processes, Some(1));
    assert_eq!(second_probe.running_processes, Some(1));
    assert_eq!(first_probe.shell_pid, Some(first_anchor.pid));
    assert_eq!(second_probe.shell_pid, Some(second_anchor.pid));
    assert_eq!(
        first
            .control
            .probe_agent(None, &registry, Duration::from_secs(5), 4096)
            .await,
        cob_agent::ProcessProbe::Unavailable
    );

    first.terminal.kill();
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
    let anchor = session.anchor.as_ref().expect("synthetic shell anchor");

    let stable = session
        .control
        .probe_shell_cwd(Some(anchor), Duration::from_secs(5), 64 * 1024)
        .await;
    assert_eq!(stable.as_deref(), Some("/srv/app"));

    let changed = session
        .control
        .probe_shell_cwd(Some(anchor), Duration::from_secs(5), 64 * 1024)
        .await;
    assert_eq!(
        changed, None,
        "a shell start-time change after the cwd read must reject the result"
    );

    session.terminal.kill();
    session.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incomplete_anchor_identity_falls_back_without_waiting_for_the_deadline() {
    let (session, _dir) = tokio::time::timeout(
        Duration::from_secs(4),
        local_session(EchoServer {
            fail_anchor: true,
            ..EchoServer::new()
        }),
    )
    .await
    .expect("the explicit anchor failure must not wait for the setup deadline");
    assert!(session.anchor.is_none());

    session.terminal.kill();
    session.control.shutdown().await;
}
