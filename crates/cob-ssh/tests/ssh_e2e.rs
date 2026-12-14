//! End-to-end SSH test against an in-process russh server.
//!
//! It exercises the real path: TCP, host-key trust, public-key auth, session
//! channel, PTY request, shell request, byte forwarding, and the session actor.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cob_ssh::{SshAuth, SshConfig, SshSession, connect, connect_session};
use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::rand_core::UnwrapErr;
use russh::keys::{Algorithm, PrivateKey};
use russh::server::{Auth, ChannelOpenHandle, Handler as ServerHandler, Msg, Server as _};
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;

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
}

impl EchoServer {
    fn new() -> Self {
        Self {
            synthetic_ps: false,
            fail_anchor: false,
        }
    }
}

impl russh::server::Server for EchoServer {
    type Handler = EchoHandler;

    fn new_client(&mut self, _peer: Option<std::net::SocketAddr>) -> Self::Handler {
        EchoHandler {
            synthetic_ps: self.synthetic_ps,
            fail_anchor: self.fail_anchor,
            next_shell_pid: 150,
            last_anchor_pid: None,
            cwd_probes: 0,
        }
    }
}

struct EchoHandler {
    synthetic_ps: bool,
    fail_anchor: bool,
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
        reply.accept().await;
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
async fn control_exec_shares_the_connection() {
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

    let (first, second, third, fourth, fifth) = tokio::join!(
        session.control.open_shell(&config),
        session.control.open_shell(&config),
        session.control.open_shell(&config),
        session.control.open_shell(&config),
        session.control.open_shell(&config),
    );
    let shells = [
        first.expect("the first additional shell"),
        second.expect("the second additional shell"),
        third.expect("the third additional shell"),
        fourth.expect("the fourth additional shell"),
        fifth.expect("the fifth additional shell"),
    ];
    for shell in &shells {
        assert!(shell.control.is_connected().await);
    }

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
    let _ = session.terminal;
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
