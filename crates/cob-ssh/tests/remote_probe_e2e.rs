//! Opt-in verification of the SSH process probe against a real host.
//!
//! The test is ignored by default. Run it only against a disposable account:
//!
//! ```text
//! COBDECK_TEST_SSH_HOST=example COBDECK_TEST_SSH_PORT=22 \
//! COBDECK_TEST_SSH_USER=me COBDECK_TEST_SSH_PASSWORD=... \
//! cargo test -p cob-ssh --test remote_probe_e2e -- --ignored --nocapture
//! ```
//!
//! Credentials are read from the environment and never written anywhere. The
//! test creates `/tmp/cobdeck-probe/claude` (a copy of `/bin/sleep`) to have a
//! harmless process whose executable name matches an agent, then removes it.

use std::time::{Duration, Instant};

use cob_agent::{ProcessProbe, RegistryAgent, resolve_registry};
use cob_ssh::{SshAuth, SshConfig, connect_session};

fn config(temp: &std::path::Path) -> Option<SshConfig> {
    let host = std::env::var("COBDECK_TEST_SSH_HOST").ok()?;
    let user = std::env::var("COBDECK_TEST_SSH_USER").ok()?;
    let password = std::env::var("COBDECK_TEST_SSH_PASSWORD").ok()?;
    let port = std::env::var("COBDECK_TEST_SSH_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(22);
    // `COBDECK_TEST_SSH_KNOWN_HOSTS` verifies the exact file the app uses;
    // otherwise the key is trusted into a scratch file.
    let known_hosts_path = std::env::var_os("COBDECK_TEST_SSH_KNOWN_HOSTS")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| temp.join("known_hosts"));
    Some(SshConfig {
        host,
        port,
        user,
        auth: SshAuth::Password(password.into()),
        cols: 100,
        rows: 30,
        scrollback: 2_000,
        accept_unknown_host_key: true,
        known_hosts_path: Some(known_hosts_path),
        known_hosts_fallback_path: None,
        inactivity_timeout: None,
        max_transports: cob_ssh::DEFAULT_MAX_TRANSPORTS,
        idle_transport_timeout: cob_ssh::DEFAULT_IDLE_TRANSPORT_TIMEOUT,
    })
}

async fn wait_for_text(
    handle: &cob_session::SessionHandle,
    needle: &str,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(frame) = handle.frames().peek() {
            if frame.visible_text().contains(needle) {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

async fn probe_agent(
    session: &cob_ssh::SshSession,
    registry: &[RegistryAgent],
    timeout: Duration,
) -> ProcessProbe {
    match session
        .control
        .probe_processes_for_shell(&session.link, None, registry, timeout, 512 * 1024)
        .await
    {
        Some(observation) => ProcessProbe::Snapshot(observation.agent),
        None => ProcessProbe::Unavailable,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires COBDECK_TEST_SSH_* and a disposable host"]
async fn probe_reads_the_real_remote_process_tree() {
    let known_hosts = tempfile::tempdir().expect("temp dir");
    let Some(config) = config(known_hosts.path()) else {
        eprintln!("skipped: COBDECK_TEST_SSH_* is not set");
        return;
    };

    let session = connect_session(config).await.expect("ssh connect");
    if let Some(warning) = &session.warning {
        eprintln!("connection warning: {warning}");
    }
    let registry = resolve_registry(&[], &[]);
    let timeout = Duration::from_secs(8);

    session.terminal.write(b"echo COBDECK_READY\r");
    assert!(
        wait_for_text(&session.terminal, "COBDECK_READY", Duration::from_secs(15)).await,
        "remote shell did not answer"
    );

    let environment = session
        .control
        .exec(
            "uname -srm; ps --version 2>&1 | head -1",
            Duration::from_secs(6),
            4096,
        )
        .await
        .expect("environment probe");
    eprintln!("remote: {}", environment.stdout_text().trim());

    // No agent yet: the sshd-root assumption must hold and report "none",
    // not Unavailable.
    let baseline = probe_agent(&session, &registry, timeout).await;
    eprintln!("baseline probe: {baseline:?}");
    assert!(
        matches!(baseline, ProcessProbe::Snapshot(None)),
        "expected an empty snapshot, got {baseline:?}"
    );

    // A renamed copy of `sleep` is a direct-name agent match without changing
    // anything on the remote host.
    session.terminal.write(
        b"mkdir -p /tmp/cobdeck-probe && cp /bin/sleep /tmp/cobdeck-probe/claude && /tmp/cobdeck-probe/claude 300 &\r",
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut found = None;
    while Instant::now() < deadline {
        match probe_agent(&session, &registry, timeout).await {
            ProcessProbe::Snapshot(Some(found_agent)) => {
                found = Some(found_agent);
                break;
            }
            ProcessProbe::Snapshot(None) => {}
            ProcessProbe::Unavailable => panic!("probe became unavailable"),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let found = found.expect("the fake agent was not attributed");
    eprintln!(
        "attributed: {} ({}) pid {} via {:?}",
        found.agent.id, found.name, found.pid, found.kind
    );
    assert_eq!(found.agent.id, "claude");
    assert!(
        found.name.ends_with("claude"),
        "unexpected name {}",
        found.name
    );

    session
        .terminal
        .write(b"pkill -f /tmp/cobdeck-probe/claude; rm -rf /tmp/cobdeck-probe\r");
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut cleared = false;
    while Instant::now() < deadline {
        if matches!(
            probe_agent(&session, &registry, timeout).await,
            ProcessProbe::Snapshot(None)
        ) {
            cleared = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(cleared, "the agent exit was not observed");

    session.control.shutdown().await;
}
