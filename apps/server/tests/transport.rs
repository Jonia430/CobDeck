//! End-to-end tests for the persistent daemon transport (`--daemon` /
//! `--attach`) against the real `cobdeck-server` binary.
//!
//! Note: these tests were written and executed on Windows only. The Unix
//! socket branch lives behind `cfg(unix)` in the server but is not verified on
//! this machine.

mod common;

use std::process::Stdio;

use cob_server_client::CommandConnection;
use cob_server_protocol::{
    ListWorkspacesResult, METHOD_WORKSPACE_LIST, METHOD_WORKSPACE_OPEN, OpenWorkspaceParams,
    PROTOCOL_VERSION, WorkspaceInfo,
};
use common::*;
use serde_json::json;
use tokio::process::Command as TokioCommand;

#[tokio::test]
async fn idle_upgrade_waits_for_peers_and_retires_without_a_signal() {
    use cob_server_protocol::METHOD_UPGRADE_WHEN_IDLE;
    for with_peer in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(".cobdeck");
        let mut daemon = DaemonProcess::start(&root, 60_000).await;
        let first = connect_attach(&root, 60_000).await;
        assert!(
            first
                .welcome
                .capabilities
                .iter()
                .any(|c| c == METHOD_UPGRADE_WHEN_IDLE)
        );
        let peer = if with_peer {
            Some(connect_attach(&root, 60_000).await)
        } else {
            None
        };
        let ready = first
            .client
            .request(METHOD_UPGRADE_WHEN_IDLE, json!({}))
            .await
            .unwrap();
        assert_eq!(ready, json!(!with_peer));
        close_attach(first).await;
        if let Some(peer) = peer {
            daemon.assert_running();
            assert_eq!(peer.client.health().await.unwrap().status, "ok");
            close_attach(peer).await;
        }
        daemon.wait_for_retirement();
    }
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
async fn attach_auto_spawns_daemon_and_exits_only_after_last_client_ttl() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");

    let mut command = attach_command(&state_dir, 120);
    command.args(["--session-idle-ttl-seconds", "2"]);
    let connection = cob_server_client::connect_command(
        &mut command,
        cob_server_client::ClientIdentity::default(),
    )
    .await
    .unwrap();
    // The attach bridge forwards --heartbeat-ms to the daemon it launched.
    assert_eq!(connection.welcome.heartbeat_interval_ms, 120);
    let attach_pid = connection.child.id().expect("attach child id");
    let daemon_pid = lock_pid(&state_dir).expect("daemon pid in lock file");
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
    // Keep a second connection alive beyond the TTL. No PID-based cleanup:
    // the daemon owns its shutdown, even if an assertion fails.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert_eq!(again.client.health().await.unwrap().status, "ok");
    assert!(close_attach(again).await.success());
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
