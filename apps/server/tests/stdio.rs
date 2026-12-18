//! End-to-end checks for the stdio server binary and the async client.

use std::path::Path;
use std::time::Duration;

use cob_server_client::{ClientError, ClientIdentity, connect_command};
use cob_server_protocol::{
    CAPABILITY_ECHO, CAPABILITY_HEALTH, ClientMessage, ErrorCode, PROTOCOL_VERSION, PlatformInfo,
    ServerInfo, ServerMessage, decode, encode,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

fn server_command(state_dir: &Path, heartbeat_ms: u64) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cobdeck-server"));
    command
        .arg("--stdio")
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--heartbeat-ms")
        .arg(heartbeat_ms.to_string());
    command
}

async fn wait_exit(child: &mut tokio::process::Child) -> std::process::ExitStatus {
    timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("server did not exit in time")
        .expect("failed to wait for server")
}

#[tokio::test]
async fn handshake_health_echo_heartbeat_and_graceful_close() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut connection = connect_command(
        &mut server_command(&state_dir, 50),
        ClientIdentity::default(),
    )
    .await
    .expect("handshake");

    assert_eq!(connection.welcome.protocol_version, PROTOCOL_VERSION);
    assert_eq!(connection.welcome.server_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(connection.welcome.platform, PlatformInfo::current());
    assert!(
        connection
            .welcome
            .capabilities
            .contains(&CAPABILITY_HEALTH.to_string())
    );
    assert!(
        connection
            .welcome
            .capabilities
            .contains(&CAPABILITY_ECHO.to_string())
    );
    assert_eq!(connection.welcome.heartbeat_interval_ms, 50);

    let health = connection.client.health().await.unwrap();
    assert_eq!(health.status, "ok");
    assert_eq!(health.protocol_version, PROTOCOL_VERSION);
    assert_eq!(health.server_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(health.platform, PlatformInfo::current());

    let payload = serde_json::json!({"nested": [1, "two", null], "ok": true});
    assert_eq!(
        connection.client.echo(payload.clone()).await.unwrap(),
        payload
    );

    connection
        .client
        .ping(Duration::from_secs(2))
        .await
        .unwrap();

    // Several heartbeat intervals pass; the client reader answers pings so the
    // connection must stay healthy.
    tokio::time::sleep(Duration::from_millis(280)).await;
    assert!(!connection.client.is_closed());
    assert_eq!(connection.client.health().await.unwrap().status, "ok");

    connection.client.close().await;
    let status = wait_exit(&mut connection.child).await;
    assert!(
        status.success(),
        "graceful close should exit cleanly: {status:?}"
    );
    // State layout exists and the lock file was removed on exit.
    assert!(state_dir.join("state").join("workspaces").is_dir());
    assert!(!state_dir.join("state").join("server.lock").exists());
}

#[tokio::test]
async fn single_instance_lock_and_reconnect_after_clean_exit() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");

    let mut first = connect_command(
        &mut server_command(&state_dir, 50),
        ClientIdentity::default(),
    )
    .await
    .unwrap();
    assert_eq!(first.client.health().await.unwrap().status, "ok");

    let error = match connect_command(
        &mut server_command(&state_dir, 50),
        ClientIdentity::default(),
    )
    .await
    {
        Ok(_) => panic!("second server must not acquire the same state directory"),
        Err(error) => error,
    };
    match error {
        ClientError::Protocol(error) => assert_eq!(error.code, ErrorCode::AlreadyRunning),
        other => panic!("expected already_running, got {other:?}"),
    }

    first.client.close().await;
    assert!(wait_exit(&mut first.child).await.success());

    // Reconnect (new server process) on the same state directory.
    let mut second = connect_command(
        &mut server_command(&state_dir, 50),
        ClientIdentity::default(),
    )
    .await
    .expect("reconnect after graceful close");
    assert_eq!(second.client.health().await.unwrap().status, "ok");
    second.client.close().await;
    assert!(wait_exit(&mut second.child).await.success());
}

#[tokio::test]
async fn abrupt_disconnect_releases_lock_for_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");

    let mut first = connect_command(
        &mut server_command(&state_dir, 50),
        ClientIdentity::default(),
    )
    .await
    .unwrap();
    assert_eq!(first.client.health().await.unwrap().status, "ok");

    // Simulate the transport dying without a goodbye: kill the server process.
    first.child.start_kill().unwrap();
    let _ = wait_exit(&mut first.child).await;
    drop(first.client);

    let mut second = connect_command(
        &mut server_command(&state_dir, 50),
        ClientIdentity::default(),
    )
    .await
    .expect("reconnect after crash");
    assert_eq!(second.client.health().await.unwrap().status, "ok");
    second.client.close().await;
    assert!(wait_exit(&mut second.child).await.success());
}

#[tokio::test]
async fn raw_protocol_version_mismatch_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut command = server_command(&state_dir, 1000);
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();

    let hello = ClientMessage::Hello {
        protocol_version: PROTOCOL_VERSION + 1,
        client_version: "0.0.0".into(),
        capabilities: vec![],
    };
    let mut bytes = encode(&hello).unwrap();
    bytes.push(b'\n');
    stdin.write_all(&bytes).await.unwrap();
    stdin.flush().await.unwrap();

    let line = timeout(Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let message: ServerMessage = decode(line.as_bytes()).unwrap();
    match message {
        ServerMessage::Error { error } => assert_eq!(error.code, ErrorCode::UnsupportedProtocol),
        other => panic!("expected unsupported_protocol, got {other:?}"),
    }
    drop(stdin);
    let _ = wait_exit(&mut child).await;
}

#[tokio::test]
async fn heartbeat_timeout_closes_unresponsive_client() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut command = server_command(&state_dir, 40);
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();

    let hello = ClientMessage::Hello {
        protocol_version: PROTOCOL_VERSION,
        client_version: "0.0.0".into(),
        capabilities: vec![],
    };
    let mut bytes = encode(&hello).unwrap();
    bytes.push(b'\n');
    stdin.write_all(&bytes).await.unwrap();
    stdin.flush().await.unwrap();

    // Read until the server reports the missed heartbeats; never send a pong.
    let mut saw_timeout = false;
    for _ in 0..10 {
        let line = timeout(Duration::from_secs(5), lines.next_line())
            .await
            .expect("server stalled before heartbeat timeout")
            .unwrap();
        let Some(line) = line else { break };
        let message: ServerMessage = decode(line.as_bytes()).unwrap();
        if matches!(&message, ServerMessage::Error { error } if error.code == ErrorCode::HeartbeatTimeout)
        {
            saw_timeout = true;
            break;
        }
    }
    assert!(saw_timeout, "server must report heartbeat_timeout");
    let status = wait_exit(&mut child).await;
    assert!(status.success());
}

#[tokio::test]
async fn info_and_version_one_shot_modes() {
    let output = Command::new(env!("CARGO_BIN_EXE_cobdeck-server"))
        .arg("--info")
        .output()
        .await
        .unwrap();
    assert!(output.status.success());
    let info: ServerInfo = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(info.server_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(info.protocol_version, PROTOCOL_VERSION);
    assert_eq!(info.platform, PlatformInfo::current());
    assert!(info.capabilities.contains(&CAPABILITY_HEALTH.to_string()));
    assert!(info.capabilities.contains(&CAPABILITY_ECHO.to_string()));

    let output = Command::new(env!("CARGO_BIN_EXE_cobdeck-server"))
        .arg("--version")
        .output()
        .await
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("cobdeck-server"));
    assert!(text.contains(env!("CARGO_PKG_VERSION")));
}
