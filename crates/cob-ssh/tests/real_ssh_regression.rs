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
//!   cargo test -p cob-ssh --test real_ssh_regression -- --ignored --nocapture
//!
//! `COBDECK_REAL_SSH_PANES` overrides the shell count (default 100).

use std::time::Duration;

use cob_ssh::{SshAuth, SshConfig, SshControl, SshSession, connect_session};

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

/// Count the remote login sessions and interactive-shell processes owned by
/// `user`. One steady connection contributes the same counts every time, so
/// comparing against a baseline detects transports or shells left behind after
/// the panes and pool are closed.
async fn remote_process_counts(control: &SshControl, user: &str) -> (usize, usize) {
    let output = control
        .exec(
            "ps -eo user:32=,tty=,args=",
            Duration::from_secs(10),
            512 * 1024,
        )
        .await
        .expect("remote process snapshot");
    assert!(
        !output.timed_out && !output.rejected && !output.truncated,
        "remote ps failed: {}",
        output.stderr_text()
    );
    let session_prefix = format!("sshd: {user}@");
    let mut sessions = 0;
    let mut pty_processes = 0;
    for line in output.stdout_text().lines() {
        let mut fields = line.split_whitespace();
        let Some(owner) = fields.next() else { continue };
        let Some(tty) = fields.next() else { continue };
        if owner != user {
            continue;
        }
        if line.contains(&session_prefix) {
            sessions += 1;
        }
        if tty.starts_with("pts/") {
            pty_processes += 1;
        }
    }
    (sessions, pty_processes)
}

async fn steady_remote_process_counts(control: &SshControl, user: &str) -> (usize, usize) {
    let mut previous = remote_process_counts(control, user).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let next = remote_process_counts(control, user).await;
        if next == previous {
            return next;
        }
        previous = next;
    }
    previous
}

async fn wait_for_remote_cleanup(
    control: &SshControl,
    user: &str,
    baseline: (usize, usize),
    timeout: Duration,
) -> (usize, usize) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let counts = remote_process_counts(control, user).await;
        if counts == baseline || tokio::time::Instant::now() >= deadline {
            return counts;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn remote_ps_table(control: &SshControl, user: &str) -> String {
    let command = format!("ps -eo user:32=,pid=,ppid=,tty=,stat=,lstart=,args= | grep '^{user}'");
    match control
        .exec(&command, Duration::from_secs(10), 1024 * 1024)
        .await
    {
        Ok(output) => output.stdout_text(),
        Err(error) => format!("ps failed: {error:#}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires COBDECK_REAL_SSH_HOST, COBDECK_REAL_SSH_USER and COBDECK_REAL_SSH_PASSWORD"]
async fn real_server_terminals_reconnect_and_release() {
    let total_panes = std::env::var("COBDECK_REAL_SSH_PANES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_PANES);
    tokio::time::timeout(Duration::from_secs(240 + total_panes as u64 * 2), async {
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
            user: user.clone(),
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
        let baseline = steady_remote_process_counts(&first_control, &user).await;
        eprintln!(
            "real SSH baseline: {} sshd session processes / {} pty processes",
            baseline.0, baseline.1
        );
        let original = open_and_verify_panes_eagerly(first, &config, total_panes).await;
        assert_eq!(original.len(), total_panes);
        eprintln!("real SSH connected: {WORKSPACES} workspaces / {total_panes} terminals");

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
        let after_first = wait_for_remote_cleanup(
            &reconnected_control,
            &user,
            baseline,
            Duration::from_secs(60),
        )
        .await;
        if after_first != baseline {
            eprintln!(
                "remote processes after first round:\n{}",
                remote_ps_table(&reconnected_control, &user).await
            );
        }
        assert_eq!(
            after_first, baseline,
            "closing the first pool left remote sessions or shells behind"
        );
        let restored = open_and_verify_panes_eagerly(reconnected, &config, total_panes).await;
        assert_eq!(restored.len(), total_panes);
        eprintln!("real SSH reconnected: {WORKSPACES} workspaces / {total_panes} terminals");

        for pane in restored {
            pane.terminal.kill();
        }
        reconnected_control.shutdown().await;

        // A single fresh connection has the same steady-state process
        // counts as the baseline, so any extra remote session or pty
        // process is residue from the closed panes.
        let probe = connect_session(config.clone())
            .await
            .expect("real SSH cleanup probe");
        let after_second =
            wait_for_remote_cleanup(&probe.control, &user, baseline, Duration::from_secs(60)).await;
        if after_second != baseline {
            eprintln!(
                "remote processes after second round:\n{}",
                remote_ps_table(&probe.control, &user).await
            );
        }
        assert_eq!(
            after_second, baseline,
            "closing the second pool left remote sessions or shells behind"
        );
        eprintln!(
            "real SSH cleanup: sessions={}, pty_processes={} (matches baseline)",
            after_second.0, after_second.1
        );
        probe.terminal.kill();
        probe.control.shutdown().await;
    })
    .await
    .unwrap_or_else(|_| panic!("real SSH {total_panes}-terminal regression timed out"));
}
