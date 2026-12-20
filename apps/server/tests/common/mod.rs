#![allow(dead_code)]

//! Shared helpers for the daemon/attach integration tests.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use cob_server_client::{ClientIdentity, CommandConnection, connect_command};
use cobdeck_server::state::StateLayout;
use cobdeck_server::transport::{connect_endpoint, ipc_endpoint};
use tokio::process::Command as TokioCommand;
use tokio::time::timeout;

pub(crate) fn lock_path(state_dir: &Path) -> std::path::PathBuf {
    state_dir.join("state").join("server.lock")
}

pub(crate) fn lock_pid(state_dir: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(lock_path(state_dir)).ok()?;
    text.lines().find_map(|line| {
        line.strip_prefix("pid=")
            .and_then(|value| value.trim().parse::<u32>().ok())
    })
}

pub(crate) async fn wait_ready(state_dir: &Path) {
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

pub(crate) fn attach_command(state_dir: &Path, heartbeat_ms: u64) -> TokioCommand {
    let mut command = TokioCommand::new(env!("CARGO_BIN_EXE_cobdeck-server"));
    command
        .arg("--attach")
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--heartbeat-ms")
        .arg(heartbeat_ms.to_string());
    command
}

pub(crate) async fn connect_attach(state_dir: &Path, heartbeat_ms: u64) -> CommandConnection {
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

pub(crate) async fn wait_exit(child: &mut tokio::process::Child) -> std::process::ExitStatus {
    timeout(Duration::from_secs(10), child.wait())
        .await
        .expect("attach bridge did not exit in time")
        .expect("failed to wait for attach bridge")
}

/// A daemon started directly by the test; killed by exact child handle on drop.
pub(crate) struct DaemonProcess {
    child: Child,
}

impl DaemonProcess {
    pub(crate) async fn start(state_dir: &Path, heartbeat_ms: u64) -> Self {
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

    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    pub(crate) fn assert_running(&mut self) {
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
pub(crate) struct LockPidGuard {
    pub(crate) pid: Option<u32>,
}

impl LockPidGuard {
    pub(crate) fn watch(state_dir: &Path) -> Self {
        Self {
            pid: lock_pid(state_dir),
        }
    }

    pub(crate) fn terminate(mut self) {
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
pub(crate) fn terminate_pid(pid: u32) {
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
pub(crate) fn terminate_pid(pid: u32) {
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
}

#[cfg(windows)]
pub(crate) fn pid_alive(pid: u32) -> bool {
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
pub(crate) fn pid_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

pub(crate) async fn wait_pid_exited(pid: u32) {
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
pub(crate) async fn close_attach(connection: CommandConnection) -> std::process::ExitStatus {
    let CommandConnection {
        client, mut child, ..
    } = connection;
    client.close().await;
    wait_exit(&mut child).await
}
