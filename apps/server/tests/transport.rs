//! End-to-end tests for the persistent daemon transport (`--daemon` /
//! `--attach`) against the real `cobdeck-server` binary.
//!
//! Note: these tests were written and executed on Windows only. The Unix
//! socket branch lives behind `cfg(unix)` in the server but is not verified on
//! this machine.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use cob_server_client::{ClientIdentity, CommandConnection, connect_command};
use cob_server_protocol::{
    ListWorkspacesResult, METHOD_WORKSPACE_LIST, METHOD_WORKSPACE_OPEN, OpenWorkspaceParams,
    PROTOCOL_VERSION, WorkspaceInfo,
};
use cobdeck_server::state::StateLayout;
use cobdeck_server::transport::{connect_endpoint, ipc_endpoint};
use serde_json::json;
use tokio::process::Command as TokioCommand;
use tokio::time::timeout;

fn lock_path(state_dir: &Path) -> std::path::PathBuf {
    state_dir.join("state").join("server.lock")
}

fn lock_pid(state_dir: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(lock_path(state_dir)).ok()?;
    text.lines().find_map(|line| {
        line.strip_prefix("pid=")
            .and_then(|value| value.trim().parse::<u32>().ok())
    })
}

async fn wait_ready(state_dir: &Path) {
    let layout = StateLayout::new(state_dir);
    layout.ensure().expect("prepare state layout");
    let endpoint = ipc_endpoint(&layout).expect("derive endpoint");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match connect_endpoint(&endpoint) {
            Ok(stream) => {
                drop(stream);
                return;
            }
            Err(error) if Instant::now() < deadline => {
                let _ = error;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("daemon endpoint never became ready: {error}"),
        }
    }
}

fn attach_command(state_dir: &Path, heartbeat_ms: u64) -> TokioCommand {
    let mut command = TokioCommand::new(env!("CARGO_BIN_EXE_cobdeck-server"));
    command
        .arg("--attach")
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--heartbeat-ms")
        .arg(heartbeat_ms.to_string());
    command
}

async fn connect_attach(state_dir: &Path, heartbeat_ms: u64) -> CommandConnection {
    timeout(
        Duration::from_secs(20),
        connect_command(
            &mut attach_command(state_dir, heartbeat_ms),
            ClientIdentity::default(),
        ),
    )
    .await
    .expect("attach did not finish the handshake in time")
    .expect("attach handshake failed")
}

async fn wait_exit(child: &mut tokio::process::Child) -> std::process::ExitStatus {
    timeout(Duration::from_secs(10), child.wait())
        .await
        .expect("attach bridge did not exit in time")
        .expect("failed to wait for attach bridge")
}

/// A daemon started directly by the test; killed by exact child handle on drop.
struct DaemonProcess {
    child: Child,
}

impl DaemonProcess {
    async fn start(state_dir: &Path, heartbeat_ms: u64) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_cobdeck-server"))
            .arg("--daemon")
            .arg("--state-dir")
            .arg(state_dir)
            .arg("--heartbeat-ms")
            .arg(heartbeat_ms.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn daemon");
        let daemon = Self { child };
        wait_ready(state_dir).await;
        daemon
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn assert_running(&mut self) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "daemon exited unexpectedly"
        );
    }
}

impl Drop for DaemonProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Kills the exact PID recorded in `state/server.lock` on drop. Used only for
/// a daemon that `--attach` started on our behalf, where this process has no
/// child handle; never kills by image name.
struct LockPidGuard {
    pid: Option<u32>,
}

impl LockPidGuard {
    fn watch(state_dir: &Path) -> Self {
        Self {
            pid: lock_pid(state_dir),
        }
    }

    fn terminate(mut self) {
        if let Some(pid) = self.pid.take() {
            terminate_pid(pid);
        }
    }
}

impl Drop for LockPidGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            terminate_pid(pid);
        }
    }
}

#[cfg(windows)]
fn terminate_pid(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !handle.is_null() {
            TerminateProcess(handle, 1);
            CloseHandle(handle);
        }
    }
}

#[cfg(unix)]
fn terminate_pid(pid: u32) {
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut exit_code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut exit_code);
        CloseHandle(handle);
        ok != 0 && exit_code == STILL_ACTIVE
    }
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

async fn wait_pid_exited(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while pid_alive(pid) {
        assert!(
            Instant::now() < deadline,
            "daemon pid {pid} did not exit after termination"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Close a protocol connection gracefully and wait for its attach process.
async fn close_attach(connection: CommandConnection) -> std::process::ExitStatus {
    let CommandConnection {
        client, mut child, ..
    } = connection;
    client.close().await;
    wait_exit(&mut child).await
}

#[tokio::test]
async fn daemon_attach_handshake_health_and_graceful_close() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut daemon = DaemonProcess::start(&state_dir, 60_000).await;

    let connection = connect_attach(&state_dir, 60_000).await;
    assert_eq!(connection.welcome.protocol_version, PROTOCOL_VERSION);
    assert_eq!(connection.welcome.heartbeat_interval_ms, 60_000);
    assert_eq!(connection.client.health().await.unwrap().status, "ok");

    let status = close_attach(connection).await;
    assert!(
        status.success(),
        "attach bridge should exit cleanly: {status:?}"
    );
    daemon.assert_running();
}

#[tokio::test]
async fn workspace_persists_across_attached_connections_and_daemon_pid_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let workspace = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(workspace.path())
        .unwrap()
        .display()
        .to_string();

    let mut daemon = DaemonProcess::start(&state_dir, 60_000).await;
    let pid_before = lock_pid(&state_dir).expect("lock pid");
    assert_eq!(pid_before, daemon.pid());

    let first = connect_attach(&state_dir, 60_000).await;
    let opened: WorkspaceInfo = first
        .client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams { root: root.clone() },
        )
        .await
        .unwrap();
    assert_eq!(opened.root, root);
    assert!(!opened.id.is_empty());
    assert!(close_attach(first).await.success());

    daemon.assert_running();
    assert_eq!(lock_pid(&state_dir), Some(pid_before));

    let second = connect_attach(&state_dir, 60_000).await;
    let listed: ListWorkspacesResult = second
        .client
        .request_typed(METHOD_WORKSPACE_LIST, &json!({}))
        .await
        .unwrap();
    assert!(
        listed
            .workspaces
            .iter()
            .any(|workspace| workspace.id == opened.id && workspace.root == root),
        "workspace opened on the first connection is missing: {listed:?}"
    );
    assert!(close_attach(second).await.success());

    daemon.assert_running();
    assert_eq!(lock_pid(&state_dir), Some(pid_before));
}

#[tokio::test]
async fn two_concurrent_attachments_share_core() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let first_workspace = tempfile::tempdir().unwrap();
    let second_workspace = tempfile::tempdir().unwrap();
    let first_root = std::fs::canonicalize(first_workspace.path())
        .unwrap()
        .display()
        .to_string();
    let second_root = std::fs::canonicalize(second_workspace.path())
        .unwrap()
        .display()
        .to_string();

    let mut daemon = DaemonProcess::start(&state_dir, 60_000).await;
    let a = connect_attach(&state_dir, 60_000).await;
    let b = connect_attach(&state_dir, 60_000).await;

    let opened_a: WorkspaceInfo = a
        .client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: first_root.clone(),
            },
        )
        .await
        .unwrap();
    let listed_b: ListWorkspacesResult = b
        .client
        .request_typed(METHOD_WORKSPACE_LIST, &json!({}))
        .await
        .unwrap();
    assert!(
        listed_b
            .workspaces
            .iter()
            .any(|workspace| workspace.id == opened_a.id)
    );

    let opened_b: WorkspaceInfo = b
        .client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: second_root.clone(),
            },
        )
        .await
        .unwrap();
    let listed_a: ListWorkspacesResult = a
        .client
        .request_typed(METHOD_WORKSPACE_LIST, &json!({}))
        .await
        .unwrap();
    assert!(
        listed_a
            .workspaces
            .iter()
            .any(|workspace| workspace.id == opened_b.id)
    );
    assert_eq!(listed_a.workspaces.len(), 2);

    assert!(close_attach(a).await.success());
    assert!(close_attach(b).await.success());
    daemon.assert_running();
}

#[tokio::test]
async fn second_daemon_same_state_dir_fails_without_disturbing_first() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut daemon = DaemonProcess::start(&state_dir, 60_000).await;
    let pid = daemon.pid();

    let output = TokioCommand::new(env!("CARGO_BIN_EXE_cobdeck-server"))
        .arg("--daemon")
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("--heartbeat-ms")
        .arg("60000")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .expect("run second daemon");

    assert!(
        !output.status.success(),
        "second daemon must fail while the lock is held"
    );
    assert!(
        output.stdout.is_empty(),
        "second daemon must not write to protocol stdout: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("already running"),
        "expected an already-running diagnostic, got: {stderr}"
    );
    assert!(
        stderr.contains(&pid.to_string()),
        "expected the first daemon pid in the diagnostic, got: {stderr}"
    );

    let connection = connect_attach(&state_dir, 60_000).await;
    assert_eq!(connection.client.health().await.unwrap().status, "ok");
    assert_eq!(lock_pid(&state_dir), Some(pid));
    assert!(close_attach(connection).await.success());
    daemon.assert_running();
}

#[tokio::test]
async fn attach_auto_spawns_detached_daemon_and_only_lock_pid_is_terminated() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");

    let connection = connect_attach(&state_dir, 120).await;
    // The attach bridge forwards --heartbeat-ms to the daemon it launched.
    assert_eq!(connection.welcome.heartbeat_interval_ms, 120);
    let attach_pid = connection.child.id().expect("attach child id");
    let guard = LockPidGuard::watch(&state_dir);
    let daemon_pid = guard.pid.expect("daemon pid in lock file");
    assert_ne!(daemon_pid, std::process::id());
    assert_ne!(
        daemon_pid, attach_pid,
        "daemon must be a separate detached process"
    );

    assert_eq!(connection.client.health().await.unwrap().status, "ok");
    assert!(close_attach(connection).await.success());

    // The detached daemon survives the bridge and serves a fresh attachment.
    assert!(pid_alive(daemon_pid), "daemon should outlive the bridge");
    let again = connect_attach(&state_dir, 120).await;
    assert_eq!(again.client.health().await.unwrap().status, "ok");
    assert_eq!(lock_pid(&state_dir), Some(daemon_pid));
    drop(again);

    // Teardown kills only the exact PID recorded in the lock file.
    guard.terminate();
    wait_pid_exited(daemon_pid).await;
}

#[tokio::test]
async fn bridge_eof_keeps_daemon_alive_and_allows_reattach() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let workspace = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(workspace.path())
        .unwrap()
        .display()
        .to_string();

    let mut daemon = DaemonProcess::start(&state_dir, 60_000).await;
    let first = connect_attach(&state_dir, 60_000).await;
    let opened: WorkspaceInfo = first
        .client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams { root: root.clone() },
        )
        .await
        .unwrap();
    let CommandConnection {
        client,
        child: mut first_child,
        ..
    } = first;

    // Dropping the protocol client closes the attach process's stdin; the
    // bridge must end promptly without terminating the daemon.
    drop(client);
    let status = wait_exit(&mut first_child).await;
    assert!(
        status.success(),
        "attach bridge should exit cleanly after stdin EOF: {status:?}"
    );
    daemon.assert_running();

    let second = connect_attach(&state_dir, 60_000).await;
    let listed: ListWorkspacesResult = second
        .client
        .request_typed(METHOD_WORKSPACE_LIST, &json!({}))
        .await
        .unwrap();
    assert!(
        listed
            .workspaces
            .iter()
            .any(|workspace| workspace.id == opened.id),
        "workspace state must survive a bridge EOF: {listed:?}"
    );
    assert!(close_attach(second).await.success());
    daemon.assert_running();
}
