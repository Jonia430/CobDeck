//! Opt-in reproduction of the csh login-wrapper failure documented in
//! `docs/REMOTE-QUICK-OPEN-CSH-FIX.md`.
//!
//! The fixture is a disposable Linux account whose login shell is a wrapper:
//! `-c` is passed through to `csh`, while the interactive form nests
//! `csh -c csh`, and `.cshrc` execs `/bin/sh` at the prompt. The pane's shell
//! therefore sits one level below the wrapper:
//!
//! ```text
//! sshd: user@pts/N
//! `-- /usr/bin/csh -c csh        (cwd = login directory)
//!     `-- /bin/sh                (cwd = the directory the user cd'd into)
//! ```
//!
//! Both assertions below fail against the pre-fix selector: quick-open reads
//! the wrapper's login directory, and the untouched split looks busy because
//! the nested interactive shell counts as a running program.
//!
//! The test is ignored by default. Run it only against the disposable account:
//!
//! ```text
//! COBDECK_TEST_SSH_HOST=127.0.0.1 COBDECK_TEST_SSH_PORT=22 \
//! COBDECK_TEST_SSH_USER=cobcsh \
//! COBDECK_TEST_SSH_KEY=/root/cobdeck-csh-fixture/id_ed25519 \
//! COBDECK_TEST_CSH_TARGET=/home/cobcsh/project \
//! cargo test -p cob-ssh --test csh_wrapper_e2e -- --ignored --nocapture
//! ```
//!
//! Credentials are read from the environment and never written anywhere.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use cob_agent::{PS_COMMAND, resolve_registry};
use cob_ssh::{SshAuth, SshConfig, SshSession, connect_session};

const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const PROBE_MAX_OUTPUT: usize = 512 * 1024;

fn config(temp: &std::path::Path) -> Option<SshConfig> {
    let host = std::env::var("COBDECK_TEST_SSH_HOST").ok()?;
    let user = std::env::var("COBDECK_TEST_SSH_USER").ok()?;
    let auth = match (
        std::env::var_os("COBDECK_TEST_SSH_KEY"),
        std::env::var("COBDECK_TEST_SSH_PASSWORD").ok(),
    ) {
        (Some(key), _) => SshAuth::Key {
            path: PathBuf::from(key),
            passphrase: None,
        },
        (None, Some(password)) => SshAuth::Password(password.into()),
        (None, None) => return None,
    };
    let port = std::env::var("COBDECK_TEST_SSH_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(22);
    let known_hosts_path = std::env::var_os("COBDECK_TEST_SSH_KNOWN_HOSTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| temp.join("known_hosts"));
    Some(SshConfig {
        host,
        port,
        user,
        auth,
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

/// Connect to the fixture and return the session plus the directory the
/// interactive shell should be moved to.
async fn fixture() -> Option<(SshSession, String, tempfile::TempDir)> {
    let known_hosts = tempfile::tempdir().expect("temp dir");
    let Some(config) = config(known_hosts.path()) else {
        eprintln!("skipped: COBDECK_TEST_SSH_* is not set");
        return None;
    };
    let Some(target) = std::env::var("COBDECK_TEST_CSH_TARGET").ok() else {
        eprintln!("skipped: COBDECK_TEST_CSH_TARGET is not set");
        return None;
    };
    let session = connect_session(config).await.expect("ssh connect");
    if let Some(warning) = &session.warning {
        eprintln!("connection warning: {warning}");
    }
    Some((session, target, known_hosts))
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

async fn wait_for_text(
    handle: &cob_session::SessionHandle,
    needle: &str,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(frame) = handle.frames().peek()
            && frame.visible_text().contains(needle)
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// Move the interactive shell into `target`, proving the wrapper stays behind
/// in the login directory. Returns the raw `ps` snapshot for diagnostics.
async fn enter_target(session: &SshSession, target: &str) -> String {
    let marker = "COBDECK_AT_TARGET";
    session
        .terminal
        .write(format!("cd {} && echo {marker}\r", quote(target)).as_bytes());
    assert!(
        wait_for_text(&session.terminal, marker, Duration::from_secs(15)).await,
        "the interactive shell never reached the target directory"
    );
    // Let the shell settle back at its prompt before probing.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let raw = session
        .control
        .exec(PS_COMMAND, PROBE_TIMEOUT, PROBE_MAX_OUTPUT)
        .await
        .map(|output| output.stdout_text())
        .unwrap_or_default();
    eprintln!("--- remote ps snapshot ---\n{raw}--- end snapshot ---");
    raw
}

/// Recover the pane's shell identity from a plain-shell connection snapshot,
/// matching how the desktop watcher promotes an anchor asynchronously.
async fn recovered_anchor(session: &SshSession) -> cob_ssh::ShellAnchor {
    let observation = session
        .control
        .probe_processes_for_shell(
            &session.link,
            None,
            &resolve_registry(&[], &[]),
            PROBE_TIMEOUT,
            PROBE_MAX_OUTPUT,
        )
        .await
        .expect("single-shell process snapshot");
    cob_ssh::ShellAnchor::from(
        observation
            .anchor_identity
            .or(observation.shell_identity)
            .expect("stable shell identity"),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the disposable csh-wrapper account and COBDECK_TEST_SSH_*"]
async fn idle_wrapped_shell_reports_the_live_directory() {
    let Some((session, target, _known_hosts)) = fixture().await else {
        return;
    };
    enter_target(&session, &target).await;
    let anchor = recovered_anchor(&session).await;

    let cwd = session
        .control
        .probe_shell_cwd(Some(&anchor), PROBE_TIMEOUT, PROBE_MAX_OUTPUT)
        .await;
    eprintln!("probe_shell_cwd -> {cwd:?}");
    assert_eq!(
        cwd.as_deref(),
        Some(target.as_str()),
        "quick-open must open the live shell's directory, not the login wrapper's"
    );

    session.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the disposable csh-wrapper account and COBDECK_TEST_SSH_*"]
async fn idle_wrapped_shell_reports_no_running_programs() {
    let Some((session, target, _known_hosts)) = fixture().await else {
        return;
    };
    enter_target(&session, &target).await;
    let anchor = recovered_anchor(&session).await;

    let observation = session
        .control
        .probe_processes(
            Some(&anchor),
            &resolve_registry(&[], &[]),
            PROBE_TIMEOUT,
            PROBE_MAX_OUTPUT,
        )
        .await
        .expect("process snapshot");
    eprintln!("running_processes -> {:?}", observation.running_processes);
    assert_eq!(
        observation.running_processes,
        Some(0),
        "an untouched csh-wrapped pane must not look like it runs a user program"
    );

    session.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the disposable csh-wrapper account and COBDECK_TEST_SSH_*"]
async fn foreground_command_keeps_the_live_directory_and_counts_as_running() {
    let Some((session, target, _known_hosts)) = fixture().await else {
        return;
    };
    enter_target(&session, &target).await;
    let anchor = recovered_anchor(&session).await;

    session
        .terminal
        .write(b"sleep 60; echo COBDECK_SLEEP_DONE\r");
    // Wait until the probe sees the foreground command rather than the prompt.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut observed = None;
    while Instant::now() < deadline {
        let observation = session
            .control
            .probe_processes(
                Some(&anchor),
                &resolve_registry(&[], &[]),
                PROBE_TIMEOUT,
                PROBE_MAX_OUTPUT,
            )
            .await;
        if let Some(observation) = observation
            && observation
                .running_processes
                .is_some_and(|count| count >= 1)
        {
            observed = Some(observation);
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let observed = observed.expect("the foreground sleep was never observed");

    let cwd = session
        .control
        .probe_shell_cwd(Some(&anchor), PROBE_TIMEOUT, PROBE_MAX_OUTPUT)
        .await;
    eprintln!(
        "foreground: cwd={cwd:?} running={:?}",
        observed.running_processes
    );
    assert_eq!(
        cwd.as_deref(),
        Some(target.as_str()),
        "quick-open while a foreground command runs must still read the shell's directory"
    );
    assert!(
        observed.running_processes.is_some_and(|count| count >= 1),
        "a foreground command must still count as a running program"
    );

    session.control.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the PTY+exec-ignored cobcsh fixture and COBDECK_TEST_SSH_*"]
async fn anchor_is_recovered_after_pty_exec_is_ignored() {
    let Some((first, _target, _known_hosts)) = fixture().await else {
        return;
    };
    let first_anchor = recovered_anchor(&first).await;
    let config = first.control.config().clone();

    let started = Instant::now();
    let second = first
        .control
        .open_shell(&config)
        .await
        .expect("second plain shell");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "opening a plain shell must not wait for an anchor-bootstrap timeout"
    );
    let second_anchor = recovered_anchor(&second).await;
    assert_ne!(first_anchor.pid, second_anchor.pid);
    // Let the interactive shell finish its csh -> sh startup before taking a
    // one-shot validation snapshot.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Exercise agent attribution through the recovered anchor. The fake
    // process exits on its own even if the test is interrupted.
    second
        .terminal
        .write(b"bash -c 'exec -a claude sleep 5' &\r");
    let registry = resolve_registry(&[], &[]);
    let deadline = Instant::now() + Duration::from_secs(5);
    let second_observation = loop {
        if let Some(observation) = first
            .control
            .probe_processes(
                Some(&second_anchor),
                &registry,
                PROBE_TIMEOUT,
                PROBE_MAX_OUTPUT,
            )
            .await
            && observation
                .agent
                .as_ref()
                .is_some_and(|found| found.agent.id == "claude")
        {
            break observation;
        }
        assert!(
            Instant::now() < deadline,
            "the recovered second anchor never attributed its claude process"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    };
    let first_observation = first
        .control
        .probe_processes(
            Some(&first_anchor),
            &registry,
            PROBE_TIMEOUT,
            PROBE_MAX_OUTPUT,
        )
        .await
        .expect("first recovered anchor must validate against a real ps snapshot");
    let first_identity = first_observation
        .shell_identity
        .as_ref()
        .expect("first interactive shell identity");
    let second_identity = second_observation
        .shell_identity
        .as_ref()
        .expect("second interactive shell identity");
    assert_eq!(
        second_observation
            .agent
            .as_ref()
            .map(|found| found.agent.id.as_str()),
        Some("claude")
    );
    assert_eq!(first_identity.tty, first_anchor.tty);
    assert_eq!(first_identity.session, first_anchor.session);
    assert_eq!(second_identity.tty, second_anchor.tty);
    assert_eq!(second_identity.session, second_anchor.session);

    second.terminal.kill();
    first.terminal.kill();
    first.control.shutdown().await;
}
