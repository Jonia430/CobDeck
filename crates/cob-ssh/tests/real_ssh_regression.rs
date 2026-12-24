//! Opt-in regression against a real SSH server.
//!
//! Scope: this test opens the configured number of shells eagerly (default
//! 100) to verify that a real sshd accepts one transport per shell and
//! survives a reconnect. Deferred on-demand pane activation is a desktop app
//! behavior and is covered by the app-state tests, not by this file.
//!
//! Run explicitly with:
//!
//!   COBDECK_REAL_SSH_HOST=... \
//!   COBDECK_REAL_SSH_USER=... \
//!   COBDECK_REAL_SSH_PASSWORD=... \
//!   COBDECK_REAL_SSH_PANES=200 \        # optional, default 100
//!   cargo test -p cob-ssh --test real_ssh_regression -- --ignored --nocapture

use std::time::Duration;

use cob_ssh::{SshAuth, SshConfig, SshSession, connect_session};

const WORKSPACES: usize = 4;
const DEFAULT_PANES: usize = 100;

fn required_env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set for the real SSH regression"))
}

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

fn octal_printf(text: &str) -> String {
    text.bytes().map(|byte| format!("\\{byte:03o}")).collect()
}

async fn open_and_verify_panes_eagerly(
    initial: SshSession,
    config: &SshConfig,
    total_panes: usize,
) -> Vec<SshSession> {
    let control = initial.control.clone();
    let mut panes = vec![(0usize, initial)];
    for index in 1..total_panes {
        panes.push((
            index,
            control
                .open_shell(config)
                .await
                .unwrap_or_else(|error| panic!("pane {index} failed to open: {error:#}")),
        ));
    }
    assert_eq!(panes.len(), total_panes);

    let mut checks = tokio::task::JoinSet::new();
    for (index, shell) in panes {
        let workspace = index % WORKSPACES;
        let pane = index / WORKSPACES;
        let expected = format!("COBDECK-REAL-{workspace}-{pane}-OK");
        let encoded = octal_printf(&expected);
        shell
            .terminal
            .write_text(format!("printf '%b' '{encoded}'\r"));
        checks.spawn(async move {
            let echoed =
                wait_for_terminal_text(&shell.terminal, &expected, Duration::from_secs(10)).await;
            (expected, shell, echoed)
        });
    }

    let mut panes = Vec::with_capacity(total_panes);
    while let Some(result) = checks.join_next().await {
        let (expected, shell, echoed) = result.expect("terminal-check task panicked");
        assert!(echoed, "terminal did not emit {expected}");
        panes.push(shell);
    }
    panes
}

async fn wait_until_disconnected(control: &cob_ssh::SshControl, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if !control.is_connected().await {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires COBDECK_REAL_SSH_HOST, COBDECK_REAL_SSH_USER and COBDECK_REAL_SSH_PASSWORD"]
async fn real_server_four_workspaces_with_100_terminals_reconnect() {
    let total_panes = std::env::var("COBDECK_REAL_SSH_PANES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_PANES);
    tokio::time::timeout(Duration::from_secs(180 + total_panes as u64 * 2), async {
        let host = required_env("COBDECK_REAL_SSH_HOST");
        let user = required_env("COBDECK_REAL_SSH_USER");
        let password = required_env("COBDECK_REAL_SSH_PASSWORD");
        let port = std::env::var("COBDECK_REAL_SSH_PORT")
            .ok()
            .and_then(|port| port.parse().ok())
            .unwrap_or(22);
        let dir = tempfile::tempdir().unwrap();
        let config = SshConfig {
            host,
            port,
            user,
            auth: SshAuth::Password(password.into()),
            cols: 80,
            rows: 24,
            scrollback: 1000,
            accept_unknown_host_key: true,
            known_hosts_path: Some(dir.path().join("known_hosts")),
            known_hosts_fallback_path: None,
            inactivity_timeout: None,
            max_transports: total_panes.max(cob_ssh::DEFAULT_MAX_TRANSPORTS),
            idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
        };

        let first = connect_session(config.clone())
            .await
            .expect("initial real SSH connection");
        let first_control = first.control.clone();
        let original = open_and_verify_panes_eagerly(first, &config, total_panes).await;
        assert_eq!(original.len(), total_panes);
        eprintln!("real SSH connected: 4 workspaces / {total_panes} terminals");

        first_control.shutdown().await;
        assert!(
            wait_until_disconnected(&first_control, Duration::from_secs(10)).await,
            "the client did not disconnect the first transport pool"
        );
        for pane in original {
            pane.terminal.kill();
        }

        let reconnected = connect_session(config.clone())
            .await
            .expect("real SSH reconnect");
        let reconnected_control = reconnected.control.clone();
        let restored = open_and_verify_panes_eagerly(reconnected, &config, total_panes).await;
        assert_eq!(restored.len(), total_panes);
        eprintln!("real SSH reconnected: 4 workspaces / {total_panes} terminals");

        for pane in restored {
            pane.terminal.kill();
        }
        reconnected_control.shutdown().await;
    })
    .await
    .unwrap_or_else(|_| panic!("real SSH {total_panes}-terminal regression timed out"));
}
