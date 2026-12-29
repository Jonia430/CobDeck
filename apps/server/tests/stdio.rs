//! End-to-end checks for the stdio server binary and the async client.

use std::path::Path;
use std::time::Duration;

use cob_server_client::{ClientError, ClientIdentity, connect_command};
use cob_server_protocol::{
    CAPABILITY_ECHO, CAPABILITY_EVENTS, CAPABILITY_FILES, CAPABILITY_GIT, CAPABILITY_HEALTH,
    CAPABILITY_SEARCH, CAPABILITY_WORKSPACE, ClientMessage, CreateFileParams, CreateKind,
    DeleteFileParams, DeleteFileResult, DownloadBeginParams, DownloadEventState,
    DownloadProgressEvent, DownloadStatusResult, ErrorCode, EventsSinceParams, EventsSinceResult,
    FilePathParams, FilesChangedPayload, FilesFindParams, FilesFindResult, FilesSearchParams,
    FilesSearchResult, GitBranchDeleteParams, GitBranchParams, GitCommitParams, GitCommitResult,
    GitDiscardParams, GitPathsParams, GitPushParams, GitShowParams, GitShowResult, ListFilesParams,
    MAX_FILE_CHUNK_BYTES, METHOD_FILES_COPY, METHOD_FILES_CREATE, METHOD_FILES_DELETE,
    METHOD_FILES_FIND, METHOD_FILES_LIST, METHOD_FILES_READ, METHOD_FILES_READ_BYTES,
    METHOD_FILES_RENAME, METHOD_FILES_RESTORE_TRASH, METHOD_FILES_SEARCH, METHOD_FILES_STAT,
    METHOD_FILES_WRITE, METHOD_GIT_BRANCH_CREATE, METHOD_GIT_BRANCH_DELETE,
    METHOD_GIT_BRANCH_SWITCH, METHOD_GIT_BRANCHES, METHOD_GIT_COMMIT, METHOD_GIT_DIFF,
    METHOD_GIT_DISCARD, METHOD_GIT_LOG, METHOD_GIT_PUSH, METHOD_GIT_SHOW, METHOD_GIT_STAGE,
    METHOD_GIT_STATUS, METHOD_GIT_UNSTAGE, METHOD_WORKSPACE_CLOSE, METHOD_WORKSPACE_LIST,
    METHOD_WORKSPACE_OPEN, OpenWorkspaceParams, PROTOCOL_VERSION, PlatformInfo, RestoreTrashParams,
    SearchOptionsParams, ServerInfo, ServerMessage, TOPIC_FILES_CHANGED,
    TOPIC_FILES_DOWNLOAD_PROGRESS, TOPIC_FILES_UPLOAD_PROGRESS, TOPIC_GIT_CHANGED,
    TransferFileParams, UploadBeginParams, UploadEventState, UploadProgressEvent,
    UploadStatusResult, WorkspaceInfo, WriteFileParams, decode, decode_file_bytes, encode,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

fn server_command(state_dir: &Path, heartbeat_ms: u64) -> Command {
    server_command_with_args(state_dir, heartbeat_ms, &[])
}

fn server_command_with_args(state_dir: &Path, heartbeat_ms: u64, extra: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cobdeck-server"));
    command
        .arg("--stdio")
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--heartbeat-ms")
        .arg(heartbeat_ms.to_string())
        .args(extra);
    command
}

async fn wait_exit(child: &mut tokio::process::Child) -> std::process::ExitStatus {
    timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("server did not exit in time")
        .expect("failed to wait for server")
}

async fn next_upload_event(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<cob_server_client::EventView>,
) -> UploadProgressEvent {
    let event = timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("upload event timed out")
        .expect("event channel closed");
    assert_eq!(event.topic, TOPIC_FILES_UPLOAD_PROGRESS);
    serde_json::from_value(event.payload).unwrap()
}

async fn next_download_event(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<cob_server_client::EventView>,
) -> DownloadProgressEvent {
    let event = timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("download event timed out")
        .expect("event channel closed");
    assert_eq!(event.topic, TOPIC_FILES_DOWNLOAD_PROGRESS);
    serde_json::from_value(event.payload).unwrap()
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
    assert!(connection.welcome.capabilities.iter().any(|c| {
        c == cob_server_protocol::CAPABILITY_CHAT_ACCOUNT_USAGE
    }));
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
#[ignore = "requires the Codex CLI on PATH"]
async fn chat_account_usage_over_stdio_with_signed_out_codex() {
    use cob_server_protocol::{
        ChatAccountIssue, ChatAction, ChatEvent, ChatInput, ChatReply, ChatRequest, METHOD_CHAT,
    };
    let state = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "cli_auth_credentials_store = \"file\"\n").unwrap();
    let mut command = server_command(state.path(), 1000);
    command.env("CODEX_HOME", home.path())
        .env_remove("CODEX_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("CODEX_ACCESS_TOKEN");
    let mut server = connect_command(&mut command, ClientIdentity::default()).await.unwrap();
    eprintln!("isolated usage test server pid {:?}", server.child.id());
    let client = &server.client;
    let workspace: WorkspaceInfo = client.request_typed(METHOD_WORKSPACE_OPEN, &OpenWorkspaceParams {
        root: project.path().display().to_string(),
    }).await.unwrap();
    let request = |action| ChatRequest {
        workspace_id: workspace.id.clone(),
        handle: "usage-test".to_owned(),
        action,
    };
    let open = request(ChatAction::Open { agent: "codex".into(), resume: None });
    client.request_typed::<_, ChatReply>(METHOD_CHAT, &open).await.unwrap();
    timeout(Duration::from_secs(30), async {
        let mut action = ChatAction::Send { input: ChatInput::AccountUsage };
        loop {
            let reply: ChatReply = client.request_typed(METHOD_CHAT, &request(action)).await.unwrap();
            assert!(!reply.closed);
            action = ChatAction::Read;
            for event in reply.events {
                match event {
                    ChatEvent::AccountUsage { usage } => {
                        assert_eq!(usage.issue, Some(ChatAccountIssue::SignedOut));
                        assert!(usage.plan.is_none() && usage.windows.is_empty());
                        // Reading usage should leave the same thread usable.
                        action = ChatAction::Send { input: ChatInput::ListSessions };
                    }
                    ChatEvent::Sessions { error, .. } => {
                        assert!(error.is_none());
                        return;
                    }
                    ChatEvent::Error { message } => panic!("Codex failed: {message}"),
                    _ => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await.expect("Codex usage read timed out");
    client.request_typed::<_, ChatReply>(METHOD_CHAT, &request(ChatAction::Close)).await.unwrap();
    server.client.close().await;
    assert!(wait_exit(&mut server.child).await.success());
}

#[tokio::test]
async fn session_tree_survives_stdio_restart() {
    use cob_server_protocol::*;
    let state = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let open = OpenWorkspaceParams {
        root: project.path().display().to_string(),
    };
    for restart in [false, true] {
        let mut server = connect_command(
            &mut server_command(state.path(), 1000),
            ClientIdentity::default(),
        )
        .await
        .unwrap();
        eprintln!("stdio server pid {:?}", server.child.id());
        let client = &server.client;
        let mut events = client.event_receiver().await;
        let initial = client.attach_tree().await.unwrap();
        if restart {
            assert_eq!(initial.idle_days, 14);
            assert!(!initial.workspaces[0].attached);
            assert!(initial.workspaces[0].layout.is_none());
        }
        let info: WorkspaceInfo = client
            .request_typed(METHOD_WORKSPACE_OPEN, &open)
            .await
            .unwrap();
        let event = timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.topic, TOPIC_TREE_CHANGED);
        let snapshot: SessionSnapshot = serde_json::from_value(event.payload).unwrap();
        let row = &snapshot.workspaces[0];
        assert_eq!(row.id, info.id);
        let layout: WorkspaceLayout = serde_json::from_value(serde_json::json!({
            "layout":{"tabs":[{"id":"tab","title":"file","root":{"type":"leaf","pane_id":"edit"}}]},
            "panes":{"edit":PaneRecord::editor("main.rs","src/main.rs")}
        }))
        .unwrap();
        if restart {
            assert_eq!(row.layout.as_ref(), Some(&layout));
        } else {
            client
                .update_tree(&TreeUpdate {
                    workspace_id: info.id.clone(),
                    expected_revision: row.revision,
                    layout,
                })
                .await
                .unwrap();
            assert!(client.set_tree_retention(14).await.unwrap());
            assert!(client.detach_workspace(info.id).await.unwrap());
        }
        server.client.close().await;
        assert!(wait_exit(&mut server.child).await.success());
    }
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
    assert!(
        info.capabilities
            .contains(&CAPABILITY_WORKSPACE.to_string())
    );
    assert!(info.capabilities.contains(&CAPABILITY_FILES.to_string()));
    assert!(info.capabilities.contains(&CAPABILITY_GIT.to_string()));
    assert!(info.capabilities.contains(&CAPABILITY_EVENTS.to_string()));
    assert!(info.capabilities.contains(&CAPABILITY_SEARCH.to_string()));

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

type ServerLines = tokio::io::Lines<BufReader<tokio::process::ChildStdout>>;

fn frame_line(message: &ClientMessage) -> Vec<u8> {
    let mut bytes = encode(message).unwrap();
    bytes.push(b'\n');
    bytes
}

async fn read_server_message(lines: &mut ServerLines) -> ServerMessage {
    let line = timeout(Duration::from_secs(10), lines.next_line())
        .await
        .expect("server stalled")
        .expect("stdout read failed")
        .expect("server closed stdout");
    decode(line.as_bytes()).expect("invalid server frame")
}

async fn read_response(
    lines: &mut ServerLines,
    id: u64,
) -> Result<serde_json::Value, cob_server_protocol::ProtocolError> {
    match read_server_message(lines).await {
        ServerMessage::Response {
            id: response_id,
            result,
            error,
        } => {
            assert_eq!(response_id, id, "unexpected response id");
            match (result, error) {
                (Some(value), None) => Ok(value),
                (None, Some(error)) => Err(error),
                other => panic!("malformed response: {other:?}"),
            }
        }
        other => panic!("expected response {id}, got {other:?}"),
    }
}

fn write_cancel_search_fixture(root: &Path, buckets: usize, files_per_bucket: usize) {
    for bucket in 0..buckets {
        let dir = root.join(format!("bucket{bucket:02}"));
        std::fs::create_dir_all(&dir).unwrap();
        for file in 0..files_per_bucket {
            std::fs::write(
                dir.join(format!("file{file:02}.txt")),
                "alpha beta gamma delta epsilon\n",
            )
            .unwrap();
        }
    }
    std::fs::write(root.join("target.txt"), "needle marker\n").unwrap();
}

fn write_cancel_git_status_fixture(root: &Path, buckets: usize, files_per_bucket: usize) {
    for bucket in 0..buckets {
        let dir = root.join(format!("bucket{bucket:02}"));
        std::fs::create_dir_all(&dir).unwrap();
        for file in 0..files_per_bucket {
            std::fs::write(
                dir.join(format!("file{file:02}.txt")),
                "alpha beta gamma delta epsilon\n",
            )
            .unwrap();
        }
    }
    run_git(root, &["init"]);
    run_git(root, &["config", "user.email", "test@example.com"]);
    run_git(root, &["config", "user.name", "Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    run_git(root, &["add", "."]);
    run_git(root, &["commit", "-m", "initial"]);
    // Dirty every tracked file and add an untracked one so `git.status` has to
    // inspect a large working tree before it can answer.
    for bucket in 0..buckets {
        let dir = root.join(format!("bucket{bucket:02}"));
        for file in 0..files_per_bucket {
            std::fs::write(
                dir.join(format!("file{file:02}.txt")),
                "changed alpha beta gamma delta epsilon\n",
            )
            .unwrap();
        }
    }
    std::fs::write(root.join("untracked.txt"), "new\n").unwrap();
}

fn run_git(dir: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("cannot run git {args:?}: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn chunked_file_transfer_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut connection = connect_command(
        &mut server_command(&state_dir, 2000),
        ClientIdentity::default(),
    )
    .await
    .expect("handshake");
    let client = &connection.client;
    let info: WorkspaceInfo = client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: workspace.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();

    // Larger than one 4 MiB chunk frame, so the helper must send two chunks.
    let payload: Vec<u8> = (0..5 * 1024 * 1024 + 123u32)
        .map(|value| (value % 251) as u8)
        .collect();
    let written = client
        .upload_bytes(&info.id, "blob.bin", &payload, None, false)
        .await
        .unwrap();
    assert_eq!(written.size, payload.len() as u64);
    assert_eq!(std::fs::read(workspace.join("blob.bin")).unwrap(), payload);

    let downloaded = client.download_bytes(&info.id, "blob.bin").await.unwrap();
    assert_eq!(downloaded.etag, written.etag);
    assert_eq!(downloaded.size, payload.len() as u64);
    assert_eq!(decode_file_bytes(&downloaded.data).unwrap(), payload);

    let stale = client
        .upload_bytes(&info.id, "blob.bin", b"replacement", Some("stale"), false)
        .await;
    match stale {
        Err(ClientError::Protocol(error)) => {
            assert_eq!(error.code, ErrorCode::Conflict);
            assert_eq!(error.retryable, Some(true));
            let revision = error.file_revision.expect("current revision");
            assert_eq!(revision.current_etag, written.etag);
            assert_eq!(revision.mtime, written.mtime);
            assert_eq!(revision.size, written.size);
        }
        other => panic!("expected conflict, got {other:?}"),
    }
    assert_eq!(std::fs::read(workspace.join("blob.bin")).unwrap(), payload);

    let empty = client
        .upload_bytes(&info.id, "empty.bin", b"", None, false)
        .await
        .unwrap();
    assert_eq!(empty.size, 0);
    let empty_download = client.download_bytes(&info.id, "empty.bin").await.unwrap();
    assert_eq!(empty_download.size, 0);
    assert!(decode_file_bytes(&empty_download.data).unwrap().is_empty());

    connection.client.close().await;
    assert!(wait_exit(&mut connection.child).await.success());
}

#[tokio::test]
async fn resumable_and_idempotent_upload_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut connection = connect_command(
        &mut server_command(&state_dir, 2000),
        ClientIdentity::default(),
    )
    .await
    .expect("handshake");
    let client = &connection.client;
    let info: WorkspaceInfo = client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: workspace.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();

    let payload = b"resumable upload bytes";
    let begin_params = UploadBeginParams {
        workspace_id: info.id.clone(),
        path: "resume.txt".into(),
        size: Some(payload.len() as u64),
        expected_etag: None,
        force: false,
        idempotency_key: Some("resume-begin-1".into()),
    };
    let begin = client.upload_begin(&begin_params).await.unwrap();
    let replay = client.upload_begin(&begin_params).await.unwrap();
    assert_eq!(replay, begin);

    let first = client
        .upload_chunk(&begin.upload_id, 0, &payload[..5], Some("resume-chunk-1"))
        .await
        .unwrap();
    assert_eq!(first.received, 5);
    let replay_chunk = client
        .upload_chunk(&begin.upload_id, 0, &payload[..5], Some("resume-chunk-1"))
        .await
        .unwrap();
    assert_eq!(replay_chunk, first);
    let duplicate = client
        .upload_chunk(&begin.upload_id, 0, &payload[..5], None)
        .await
        .unwrap();
    assert_eq!(duplicate.received, 5);

    let mismatch = client
        .upload_chunk(&begin.upload_id, 0, b"different", None)
        .await;
    match mismatch {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::InvalidParams),
        other => panic!("expected invalid_params, got {other:?}"),
    }

    let status: UploadStatusResult = client.upload_status(&begin.upload_id).await.unwrap();
    assert_eq!(status.received, 5);
    assert_eq!(status.path, "resume.txt");
    assert_eq!(status.size, Some(payload.len() as u64));

    let mut changed = payload.to_vec();
    changed[0] ^= 1;
    assert!(matches!(
        client.resume_upload(&begin.upload_id, &changed).await,
        Err(ClientError::Protocol(error)) if error.code == ErrorCode::Conflict
    ));

    let too_small = client.resume_upload(&begin.upload_id, &payload[..3]).await;
    match too_small {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::InvalidParams),
        other => panic!("expected invalid_params, got {other:?}"),
    }

    let resumed = client
        .resume_upload(&begin.upload_id, payload)
        .await
        .unwrap();
    assert_eq!(resumed.path, "resume.txt");
    assert_eq!(resumed.size, payload.len() as u64);
    assert_eq!(
        std::fs::read(workspace.join("resume.txt")).unwrap(),
        payload
    );

    let gone = client.upload_status(&begin.upload_id).await;
    match gone {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::NotFound),
        other => panic!("expected not_found, got {other:?}"),
    }

    connection.client.close().await;
    assert!(wait_exit(&mut connection.child).await.success());
}

#[tokio::test]
async fn upload_progress_and_cancel_events_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut connection = connect_command(
        &mut server_command(&state_dir, 2000),
        ClientIdentity::default(),
    )
    .await
    .expect("handshake");
    let client = &connection.client;
    let info: WorkspaceInfo = client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: workspace.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();

    let mut events = client.event_receiver().await;
    client
        .subscribe_events_topics(&info.id, vec![TOPIC_FILES_UPLOAD_PROGRESS.to_string()])
        .await
        .unwrap();

    let begin = client
        .upload_begin(&UploadBeginParams {
            workspace_id: info.id.clone(),
            path: "event.txt".into(),
            size: Some(6),
            expected_etag: None,
            force: false,
            idempotency_key: None,
        })
        .await
        .unwrap();
    assert_eq!(
        next_upload_event(&mut events).await,
        UploadProgressEvent {
            workspace_id: info.id.clone(),
            upload_id: begin.upload_id.clone(),
            path: "event.txt".into(),
            state: UploadEventState::Started,
            received: 0,
            size: Some(6),
        }
    );
    let progress = client
        .upload_chunk(&begin.upload_id, 0, b"abc", None)
        .await
        .unwrap();
    assert_eq!(progress.received, 3);
    let progressed = next_upload_event(&mut events).await;
    assert_eq!(progressed.state, UploadEventState::Progress);
    assert_eq!(progressed.received, 3);

    let cancelled = client.upload_cancel(&begin.upload_id).await.unwrap();
    assert!(cancelled.ok);
    assert_eq!(
        next_upload_event(&mut events).await,
        UploadProgressEvent {
            workspace_id: info.id.clone(),
            upload_id: begin.upload_id.clone(),
            path: "event.txt".into(),
            state: UploadEventState::Cancelled,
            received: 3,
            size: Some(6),
        }
    );
    let gone = client.upload_status(&begin.upload_id).await;
    match gone {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::NotFound),
        other => panic!("expected not_found, got {other:?}"),
    }

    // A complete upload emits started, progress, and completed events.
    let written = client
        .upload_bytes(&info.id, "complete.txt", b"done", None, false)
        .await
        .unwrap();
    assert_eq!(written.size, 4);
    let started = next_upload_event(&mut events).await;
    assert_eq!(started.state, UploadEventState::Started);
    assert_eq!(started.path, "complete.txt");
    assert_eq!(started.received, 0);
    assert_eq!(started.size, Some(4));
    let progress = next_upload_event(&mut events).await;
    assert_eq!(progress.state, UploadEventState::Progress);
    assert_eq!(progress.received, 4);
    let completed = next_upload_event(&mut events).await;
    assert_eq!(completed.state, UploadEventState::Completed);
    assert_eq!(completed.received, 4);
    assert_eq!(completed.size, Some(4));
    assert_eq!(
        std::fs::read(workspace.join("complete.txt")).unwrap(),
        b"done"
    );

    // Upload events are retained for `events.since` replay by topic.
    let since: EventsSinceResult = client
        .request_typed(
            "events.since",
            &EventsSinceParams {
                workspace_id: info.id.clone(),
                after_seq: 0,
                topics: vec![TOPIC_FILES_UPLOAD_PROGRESS.to_string()],
            },
        )
        .await
        .unwrap();
    assert!(!since.reset);
    // Retained progress snapshots are coalesced per upload and superseded by
    // their terminal event, leaving one started/terminal pair per upload.
    assert_eq!(since.events.len(), 4);
    let states: Vec<UploadEventState> = since
        .events
        .iter()
        .map(|event| {
            assert_eq!(event.topic, TOPIC_FILES_UPLOAD_PROGRESS);
            serde_json::from_value::<UploadProgressEvent>(event.payload.clone())
                .unwrap()
                .state
        })
        .collect();
    assert_eq!(
        states,
        vec![
            UploadEventState::Started,
            UploadEventState::Cancelled,
            UploadEventState::Started,
            UploadEventState::Completed,
        ]
    );

    connection.client.close().await;
    assert!(wait_exit(&mut connection.child).await.success());
}

#[tokio::test]
async fn download_progress_and_cancel_events_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("event.bin"), b"hello world").unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut connection = connect_command(
        &mut server_command(&state_dir, 2000),
        ClientIdentity::default(),
    )
    .await
    .expect("handshake");
    let client = &connection.client;
    let info: WorkspaceInfo = client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: workspace.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();

    let mut events = client.event_receiver().await;
    client
        .subscribe_events_topics(&info.id, vec![TOPIC_FILES_DOWNLOAD_PROGRESS.to_string()])
        .await
        .unwrap();

    let begin = client
        .download_begin(&DownloadBeginParams {
            workspace_id: info.id.clone(),
            path: "event.bin".into(),
        })
        .await
        .unwrap();
    assert_eq!(begin.size, 11);
    assert_eq!(
        next_download_event(&mut events).await,
        DownloadProgressEvent {
            workspace_id: info.id.clone(),
            download_id: begin.download_id.clone(),
            path: "event.bin".into(),
            state: DownloadEventState::Started,
            transferred: 0,
            size: 11,
        }
    );
    let chunk = client
        .download_chunk(&begin.download_id, 0, 5)
        .await
        .unwrap();
    assert_eq!(decode_file_bytes(&chunk.data).unwrap(), b"hello");
    let progressed = next_download_event(&mut events).await;
    assert_eq!(progressed.state, DownloadEventState::Progress);
    assert_eq!(progressed.transferred, 5);

    let cancelled = client.download_cancel(&begin.download_id).await.unwrap();
    assert!(cancelled.ok);
    assert_eq!(
        next_download_event(&mut events).await,
        DownloadProgressEvent {
            workspace_id: info.id.clone(),
            download_id: begin.download_id.clone(),
            path: "event.bin".into(),
            state: DownloadEventState::Cancelled,
            transferred: 5,
            size: 11,
        }
    );
    let gone = client.download_chunk(&begin.download_id, 0, 1).await;
    match gone {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::NotFound),
        other => panic!("expected not_found, got {other:?}"),
    }

    // A complete download emits started, progress, and completed events.
    let downloaded = client.download_bytes(&info.id, "event.bin").await.unwrap();
    assert_eq!(downloaded.size, 11);
    assert_eq!(decode_file_bytes(&downloaded.data).unwrap(), b"hello world");
    let started = next_download_event(&mut events).await;
    assert_eq!(started.state, DownloadEventState::Started);
    assert_eq!(started.path, "event.bin");
    assert_eq!(started.transferred, 0);
    assert_eq!(started.size, 11);
    let progress = next_download_event(&mut events).await;
    assert_eq!(progress.state, DownloadEventState::Progress);
    assert_eq!(progress.transferred, 11);
    let completed = next_download_event(&mut events).await;
    assert_eq!(completed.state, DownloadEventState::Completed);
    assert_eq!(completed.transferred, 11);
    assert_eq!(completed.size, 11);

    // Download events are retained for `events.since` replay by topic.
    let since: EventsSinceResult = client
        .request_typed(
            "events.since",
            &EventsSinceParams {
                workspace_id: info.id.clone(),
                after_seq: 0,
                topics: vec![TOPIC_FILES_DOWNLOAD_PROGRESS.to_string()],
            },
        )
        .await
        .unwrap();
    assert!(!since.reset);
    // Retained progress snapshots are coalesced per download and superseded by
    // their terminal event, leaving one started/terminal pair per session.
    assert_eq!(since.events.len(), 4);
    let states: Vec<DownloadEventState> = since
        .events
        .iter()
        .map(|event| {
            assert_eq!(event.topic, TOPIC_FILES_DOWNLOAD_PROGRESS);
            serde_json::from_value::<DownloadProgressEvent>(event.payload.clone())
                .unwrap()
                .state
        })
        .collect();
    assert_eq!(
        states,
        vec![
            DownloadEventState::Started,
            DownloadEventState::Cancelled,
            DownloadEventState::Started,
            DownloadEventState::Completed,
        ]
    );

    connection.client.close().await;
    assert!(wait_exit(&mut connection.child).await.success());
}

#[tokio::test]
async fn transfer_progress_config_flags_override_throttle_and_log_quota() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("blob.bin"), b"0123456789").unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut connection = connect_command(
        &mut server_command_with_args(
            &state_dir,
            2000,
            &[
                "--upload-progress-ms",
                "0",
                "--download-progress-ms",
                "0",
                "--transfer-progress-log-limit",
                "1",
            ],
        ),
        ClientIdentity::default(),
    )
    .await
    .expect("handshake");
    let client = &connection.client;
    let info: WorkspaceInfo = client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: workspace.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();

    let mut events = client.event_receiver().await;
    client
        .subscribe_events_topics(
            &info.id,
            vec![
                TOPIC_FILES_UPLOAD_PROGRESS.to_string(),
                TOPIC_FILES_DOWNLOAD_PROGRESS.to_string(),
            ],
        )
        .await
        .unwrap();

    // With a zero throttle interval every advancing chunk emits a progress
    // event, even when chunks are sent back-to-back.
    let first_upload = client
        .upload_begin(&UploadBeginParams {
            workspace_id: info.id.clone(),
            path: "first.bin".into(),
            size: Some(4),
            expected_etag: None,
            force: false,
            idempotency_key: None,
        })
        .await
        .unwrap();
    assert_eq!(
        next_upload_event(&mut events).await.state,
        UploadEventState::Started
    );
    client
        .upload_chunk(&first_upload.upload_id, 0, b"ab", None)
        .await
        .unwrap();
    let first_progress = next_upload_event(&mut events).await;
    assert_eq!(first_progress.state, UploadEventState::Progress);
    assert_eq!(first_progress.received, 2);
    client
        .upload_chunk(&first_upload.upload_id, 2, b"cd", None)
        .await
        .unwrap();
    let second_progress = next_upload_event(&mut events).await;
    assert_eq!(second_progress.state, UploadEventState::Progress);
    assert_eq!(second_progress.received, 4);

    // A second upload retains its progress snapshot; with a quota of one it
    // evicts the first upload's retained snapshot.
    let second_upload = client
        .upload_begin(&UploadBeginParams {
            workspace_id: info.id.clone(),
            path: "second.bin".into(),
            size: Some(2),
            expected_etag: None,
            force: false,
            idempotency_key: None,
        })
        .await
        .unwrap();
    assert_eq!(
        next_upload_event(&mut events).await.state,
        UploadEventState::Started
    );
    client
        .upload_chunk(&second_upload.upload_id, 0, b"xy", None)
        .await
        .unwrap();
    assert_eq!(
        next_upload_event(&mut events).await.state,
        UploadEventState::Progress
    );

    // Download progress also advances on every chunk and shares the same
    // quota: retaining the download progress snapshot evicts the upload one.
    let download = client
        .download_begin(&DownloadBeginParams {
            workspace_id: info.id.clone(),
            path: "blob.bin".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        next_download_event(&mut events).await.state,
        DownloadEventState::Started
    );
    client
        .download_chunk(&download.download_id, 0, 3)
        .await
        .unwrap();
    let download_progress = next_download_event(&mut events).await;
    assert_eq!(download_progress.state, DownloadEventState::Progress);
    assert_eq!(download_progress.transferred, 3);
    client
        .download_chunk(&download.download_id, 3, 3)
        .await
        .unwrap();
    let download_progress = next_download_event(&mut events).await;
    assert_eq!(download_progress.state, DownloadEventState::Progress);
    assert_eq!(download_progress.transferred, 6);

    let upload_since: EventsSinceResult = client
        .request_typed(
            "events.since",
            &EventsSinceParams {
                workspace_id: info.id.clone(),
                after_seq: 0,
                topics: vec![TOPIC_FILES_UPLOAD_PROGRESS.to_string()],
            },
        )
        .await
        .unwrap();
    assert!(!upload_since.reset);
    let upload_states: Vec<UploadEventState> = upload_since
        .events
        .iter()
        .map(|event| {
            serde_json::from_value::<UploadProgressEvent>(event.payload.clone())
                .unwrap()
                .state
        })
        .collect();
    assert_eq!(
        upload_states,
        vec![UploadEventState::Started, UploadEventState::Started],
        "the shared quota of one must evict the upload progress snapshot"
    );

    let download_since: EventsSinceResult = client
        .request_typed(
            "events.since",
            &EventsSinceParams {
                workspace_id: info.id.clone(),
                after_seq: 0,
                topics: vec![TOPIC_FILES_DOWNLOAD_PROGRESS.to_string()],
            },
        )
        .await
        .unwrap();
    assert!(!download_since.reset);
    let download_states: Vec<(DownloadEventState, u64)> = download_since
        .events
        .iter()
        .map(|event| {
            let event: DownloadProgressEvent =
                serde_json::from_value(event.payload.clone()).unwrap();
            (event.state, event.transferred)
        })
        .collect();
    assert_eq!(
        download_states,
        vec![
            (DownloadEventState::Started, 0),
            (DownloadEventState::Progress, 6)
        ]
    );

    connection.client.close().await;
    assert!(wait_exit(&mut connection.child).await.success());
}

#[tokio::test]
async fn transfer_lifecycle_config_flag_isolates_quota_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut connection = connect_command(
        &mut server_command_with_args(
            &state_dir,
            2000,
            &[
                "--upload-progress-ms",
                "0",
                "--transfer-progress-log-limit",
                "1",
                "--transfer-lifecycle-log-limit",
                "1",
            ],
        ),
        ClientIdentity::default(),
    )
    .await
    .expect("handshake");
    let client = &connection.client;
    let info: WorkspaceInfo = client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: workspace.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();

    let mut events = client.event_receiver().await;
    client
        .subscribe_events_topics(&info.id, vec![TOPIC_FILES_UPLOAD_PROGRESS.to_string()])
        .await
        .unwrap();

    // A finished upload leaves its completed lifecycle event until the next
    // started event trims it under the configured lifecycle quota of one.
    let first = client
        .upload_bytes(&info.id, "first.txt", b"ab", None, false)
        .await
        .unwrap();
    assert_eq!(first.size, 2);
    let second = client
        .upload_begin(&UploadBeginParams {
            workspace_id: info.id.clone(),
            path: "second.txt".into(),
            size: Some(2),
            expected_etag: None,
            force: false,
            idempotency_key: None,
        })
        .await
        .unwrap();
    let started_seq = loop {
        let event = timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("upload event timed out")
            .expect("event channel closed");
        if event.topic != TOPIC_FILES_UPLOAD_PROGRESS {
            continue;
        }
        let payload: UploadProgressEvent = serde_json::from_value(event.payload).unwrap();
        if payload.upload_id == second.upload_id && payload.state == UploadEventState::Started {
            break event.seq;
        }
    };
    let progress = client
        .upload_chunk(&second.upload_id, 0, b"a", None)
        .await
        .unwrap();
    assert_eq!(progress.received, 1);
    let progressed = next_upload_event(&mut events).await;
    assert_eq!(progressed.upload_id, second.upload_id);
    assert_eq!(progressed.state, UploadEventState::Progress);

    let retained_upload_events = |since: &EventsSinceResult| -> Vec<(String, UploadEventState)> {
        since
            .events
            .iter()
            .filter(|event| event.topic == TOPIC_FILES_UPLOAD_PROGRESS)
            .map(|event| {
                let payload: UploadProgressEvent =
                    serde_json::from_value(event.payload.clone()).unwrap();
                (payload.upload_id, payload.state)
            })
            .collect()
    };

    // If the overall log still starts at an earlier event, the filtered replay
    // proves the old lifecycle and progress entries were evicted.
    let since: EventsSinceResult = client
        .request_typed(
            "events.since",
            &EventsSinceParams {
                workspace_id: info.id.clone(),
                after_seq: 0,
                topics: vec![TOPIC_FILES_UPLOAD_PROGRESS.to_string()],
            },
        )
        .await
        .unwrap();
    if !since.reset {
        assert_eq!(
            retained_upload_events(&since),
            vec![
                (second.upload_id.clone(), UploadEventState::Started),
                (second.upload_id.clone(), UploadEventState::Progress),
            ]
        );
    }

    // The latest lifecycle event and the latest progress snapshot are retained
    // independently, each within its own quota of one.
    let from_started: EventsSinceResult = client
        .request_typed(
            "events.since",
            &EventsSinceParams {
                workspace_id: info.id.clone(),
                after_seq: started_seq - 1,
                topics: vec![TOPIC_FILES_UPLOAD_PROGRESS.to_string()],
            },
        )
        .await
        .unwrap();
    assert!(!from_started.reset);
    assert_eq!(
        retained_upload_events(&from_started),
        vec![
            (second.upload_id.clone(), UploadEventState::Started),
            (second.upload_id.clone(), UploadEventState::Progress),
        ]
    );

    connection.client.close().await;
    assert!(wait_exit(&mut connection.child).await.success());
}

#[tokio::test]
async fn download_status_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    let payload = b"download status payload";
    std::fs::write(workspace.join("status.bin"), payload).unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut connection = connect_command(
        &mut server_command(&state_dir, 2000),
        ClientIdentity::default(),
    )
    .await
    .expect("handshake");
    let client = &connection.client;
    let info: WorkspaceInfo = client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: workspace.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();

    let begin = client
        .download_begin(&DownloadBeginParams {
            workspace_id: info.id.clone(),
            path: "status.bin".into(),
        })
        .await
        .unwrap();
    let first = client
        .download_chunk(&begin.download_id, 0, 5)
        .await
        .unwrap();
    assert_eq!(decode_file_bytes(&first.data).unwrap(), b"downl");

    let status: DownloadStatusResult = client.download_status(&begin.download_id).await.unwrap();
    assert_eq!(status.download_id, begin.download_id);
    assert_eq!(status.workspace_id, info.id);
    assert_eq!(status.path, "status.bin");
    assert_eq!(status.transferred, 5);
    assert_eq!(status.size, payload.len() as u64);
    assert_eq!(status.chunk_size, MAX_FILE_CHUNK_BYTES as u32);

    let second = client
        .download_chunk(&begin.download_id, 5, 4)
        .await
        .unwrap();
    assert_eq!(decode_file_bytes(&second.data).unwrap(), b"oad ");
    let status = client.download_status(&begin.download_id).await.unwrap();
    assert_eq!(status.transferred, 9);

    let finished = client.download_finish(&begin.download_id).await.unwrap();
    assert!(finished.ok);
    let gone = client.download_status(&begin.download_id).await;
    match gone {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::NotFound),
        other => panic!("expected not_found, got {other:?}"),
    }
    let unknown = client.download_status("download-missing").await;
    match unknown {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::NotFound),
        other => panic!("expected not_found, got {other:?}"),
    }

    connection.client.close().await;
    assert!(wait_exit(&mut connection.child).await.success());
}

#[tokio::test]
async fn idempotent_file_write_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut connection = connect_command(
        &mut server_command(&state_dir, 2000),
        ClientIdentity::default(),
    )
    .await
    .expect("handshake");
    let client = &connection.client;
    let info: WorkspaceInfo = client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: workspace.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();

    let params = WriteFileParams {
        workspace_id: info.id.clone(),
        path: "note.txt".into(),
        text: "one\n".into(),
        encoding: None,
        eol: None,
        expected_etag: None,
        force: false,
        idempotency_key: Some("stdio-write-1".into()),
    };
    let first: cob_server_protocol::FileWriteResult = client
        .request_typed(METHOD_FILES_WRITE, &params)
        .await
        .unwrap();
    std::fs::write(workspace.join("note.txt"), b"external\n").unwrap();
    let replay: cob_server_protocol::FileWriteResult = client
        .request_typed(METHOD_FILES_WRITE, &params)
        .await
        .unwrap();
    assert_eq!(replay, first);
    assert_eq!(
        std::fs::read(workspace.join("note.txt")).unwrap(),
        b"external\n"
    );

    let mismatch = client
        .request_typed::<_, cob_server_protocol::FileWriteResult>(
            METHOD_FILES_WRITE,
            &WriteFileParams {
                text: "two\n".into(),
                ..params
            },
        )
        .await;
    match mismatch {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::InvalidParams),
        other => panic!("expected invalid_params, got {other:?}"),
    }

    connection.client.close().await;
    assert!(wait_exit(&mut connection.child).await.success());
}

#[tokio::test]
async fn workspace_files_git_and_events_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("readme.txt"), "hello\n").unwrap();
    run_git(&workspace, &["init"]);
    run_git(&workspace, &["config", "user.email", "test@example.com"]);
    run_git(&workspace, &["config", "user.name", "Test"]);
    run_git(&workspace, &["config", "core.autocrlf", "false"]);
    run_git(&workspace, &["add", "readme.txt"]);
    run_git(&workspace, &["commit", "-m", "initial"]);

    let state_dir = dir.path().join(".cobdeck");
    let mut connection = connect_command(
        &mut server_command(&state_dir, 1000),
        ClientIdentity::default(),
    )
    .await
    .expect("handshake");
    let client = &connection.client;

    for capability in [
        CAPABILITY_WORKSPACE,
        CAPABILITY_FILES,
        CAPABILITY_GIT,
        CAPABILITY_EVENTS,
        CAPABILITY_SEARCH,
    ] {
        assert!(
            connection
                .welcome
                .capabilities
                .contains(&capability.to_string())
        );
    }

    let info: WorkspaceInfo = client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: workspace.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();
    assert_eq!(info.name, "project");
    assert_eq!(info.generation, 0);

    let listed: cob_server_protocol::ListWorkspacesResult = client
        .request_typed(METHOD_WORKSPACE_LIST, &serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(listed.workspaces.len(), 1);

    let listing: cob_server_protocol::FileListing = client
        .request_typed(
            METHOD_FILES_LIST,
            &ListFilesParams {
                workspace_id: info.id.clone(),
                path: String::new(),
                show_hidden: false,
            },
        )
        .await
        .unwrap();
    assert!(
        listing
            .entries
            .iter()
            .any(|entry| entry.name == "readme.txt")
    );

    let entry: cob_server_protocol::FileEntry = client
        .request_typed(
            METHOD_FILES_STAT,
            &FilePathParams {
                workspace_id: info.id.clone(),
                path: "readme.txt".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(entry.size, Some(6));

    let read: cob_server_protocol::FileContent = client
        .request_typed(
            METHOD_FILES_READ,
            &FilePathParams {
                workspace_id: info.id.clone(),
                path: "readme.txt".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(read.text, "hello\n");
    let first_etag = read.etag.clone();

    let raw: cob_server_protocol::FileBytes = client
        .request_typed(
            METHOD_FILES_READ_BYTES,
            &FilePathParams {
                workspace_id: info.id.clone(),
                path: "readme.txt".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(raw.etag, first_etag);
    assert_eq!(decode_file_bytes(&raw.data).unwrap(), b"hello\n");

    let received = client.event_receiver().await;
    let subscribed = client
        .subscribe_events_topics(&info.id, vec![TOPIC_FILES_CHANGED.to_string()])
        .await
        .unwrap();
    assert_eq!(subscribed.workspace_id, info.id);

    let written: cob_server_protocol::FileWriteResult = client
        .request_typed(
            METHOD_FILES_WRITE,
            &WriteFileParams {
                workspace_id: info.id.clone(),
                path: "readme.txt".into(),
                text: "hello\nworld\n".into(),
                encoding: Some(read.encoding),
                eol: Some(read.eol),
                expected_etag: Some(first_etag.clone()),
                force: false,
                idempotency_key: None,
            },
        )
        .await
        .unwrap();
    assert_ne!(written.etag, first_etag);

    let stale = client
        .request_typed::<_, cob_server_protocol::FileWriteResult>(
            METHOD_FILES_WRITE,
            &WriteFileParams {
                workspace_id: info.id.clone(),
                path: "readme.txt".into(),
                text: "stale\n".into(),
                encoding: None,
                eol: None,
                expected_etag: Some(first_etag),
                force: false,
                idempotency_key: None,
            },
        )
        .await;
    match stale {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::Conflict),
        other => panic!("expected conflict, got {other:?}"),
    }

    let created: cob_server_protocol::FileEntry = client
        .request_typed(
            METHOD_FILES_CREATE,
            &CreateFileParams {
                workspace_id: info.id.clone(),
                path: "draft.txt".into(),
                kind: CreateKind::File,
                idempotency_key: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(created.path, "draft.txt");
    client
        .request_typed::<_, cob_server_protocol::OperationResult>(
            METHOD_FILES_RENAME,
            &TransferFileParams {
                workspace_id: info.id.clone(),
                from: "draft.txt".into(),
                to: "final.txt".into(),
                idempotency_key: None,
            },
        )
        .await
        .unwrap();
    client
        .request_typed::<_, cob_server_protocol::OperationResult>(
            METHOD_FILES_COPY,
            &TransferFileParams {
                workspace_id: info.id.clone(),
                from: "final.txt".into(),
                to: "copy.txt".into(),
                idempotency_key: None,
            },
        )
        .await
        .unwrap();
    let deleted: DeleteFileResult = client
        .request_typed(
            METHOD_FILES_DELETE,
            &DeleteFileParams {
                workspace_id: info.id.clone(),
                path: "copy.txt".into(),
                recursive: false,
                trash: false,
                idempotency_key: None,
            },
        )
        .await
        .unwrap();
    assert!(deleted.ok);
    assert!(!deleted.recycled);

    let status: cob_server_protocol::GitStatusResult = client
        .request_typed(
            METHOD_GIT_STATUS,
            &cob_server_protocol::GitStatusParams {
                workspace_id: info.id.clone(),
            },
        )
        .await
        .unwrap();
    assert!(status.is_repo);
    assert!(
        status
            .files
            .iter()
            .any(|file| file.path == "readme.txt" && file.worktree == 'M')
    );

    let diff: cob_server_protocol::GitDiffResult = client
        .request_typed(
            METHOD_GIT_DIFF,
            &cob_server_protocol::GitDiffParams {
                workspace_id: info.id.clone(),
                path: "readme.txt".into(),
                orig_path: None,
                staged: false,
            },
        )
        .await
        .unwrap();
    assert!(diff.text.contains("+world"));

    let log_result: cob_server_protocol::GitLogResult = client
        .request_typed(
            METHOD_GIT_LOG,
            &cob_server_protocol::GitLogParams {
                offset: 0,
                workspace_id: info.id.clone(),
                limit: 5,
            },
        )
        .await
        .unwrap();
    assert_eq!(log_result.commits[0].subject, "initial");

    let shown: GitShowResult = client
        .request_typed(
            METHOD_GIT_SHOW,
            &GitShowParams {
                workspace_id: info.id.clone(),
                revision: log_result.commits[0].hash.clone(),
            },
        )
        .await
        .unwrap();
    assert!(shown.hash.starts_with(&log_result.commits[0].hash));
    assert!(shown.message.contains("initial"));
    assert!(shown.patch.contains("readme.txt"));
    assert!(!shown.truncated);

    let push = GitPushParams {
        workspace_id: info.id.clone(),
        idempotency_key: Some("retry-push".into()),
    };
    let status = cob_server_protocol::METHOD_GIT_PUSH_STATUS;
    run_git(&workspace, &["config", "push.default", "simple"]);
    let failed = client
        .request_typed::<_, cob_server_protocol::OperationResult>(METHOD_GIT_PUSH, &push)
        .await;
    assert!(matches!(failed, Err(ClientError::Protocol(_))));
    let snapshot: cob_server_protocol::GitPushStatus =
        client.request_typed(status, &push).await.unwrap();
    assert_eq!(snapshot.phase, "failed");
    run_git(dir.path(), &["init", "--bare", "origin.git"]);
    run_git(&workspace, &["remote", "add", "origin", "../origin.git"]);
    let pushed: cob_server_protocol::OperationResult =
        client.request_typed(METHOD_GIT_PUSH, &push).await.unwrap();
    assert!(pushed.ok);
    let snapshot: cob_server_protocol::GitPushStatus =
        client.request_typed(status, &push).await.unwrap();
    assert_eq!(snapshot.phase, "succeeded");

    let push_missing = client
        .request_typed::<_, cob_server_protocol::OperationResult>(
            METHOD_GIT_PUSH,
            &GitPushParams {
                workspace_id: "missing-workspace".into(),
                idempotency_key: None,
            },
        )
        .await;
    match push_missing {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::NotFound),
        other => panic!("expected not_found, got {other:?}"),
    }

    let branches: cob_server_protocol::GitBranchesResult = client
        .request_typed(
            METHOD_GIT_BRANCHES,
            &cob_server_protocol::GitBranchesParams {
                workspace_id: info.id.clone(),
            },
        )
        .await
        .unwrap();
    assert!(branches.branches.iter().any(|branch| branch.current));

    // The watcher pushes a files.changed event for the write burst.
    let mut received = received;
    let event = timeout(Duration::from_secs(5), received.recv())
        .await
        .expect("watcher event timed out")
        .expect("event channel closed");
    assert_eq!(event.topic, TOPIC_FILES_CHANGED);
    let payload: FilesChangedPayload = serde_json::from_value(event.payload).unwrap();
    assert_eq!(payload.workspace_id, info.id);
    assert!(!payload.paths.is_empty());

    let since: EventsSinceResult = client
        .request_typed(
            "events.since",
            &EventsSinceParams {
                workspace_id: info.id.clone(),
                after_seq: 0,
                topics: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert!(!since.reset);
    assert!(since.events.iter().any(|record| record.seq == event.seq));

    let git_only: EventsSinceResult = client
        .request_typed(
            "events.since",
            &EventsSinceParams {
                workspace_id: info.id.clone(),
                after_seq: 0,
                topics: vec![TOPIC_GIT_CHANGED.to_string()],
            },
        )
        .await
        .unwrap();
    assert!(!git_only.reset);
    assert!(!git_only.events.is_empty());
    assert!(
        git_only
            .events
            .iter()
            .all(|record| record.topic == TOPIC_GIT_CHANGED)
    );

    let topic_removed = client
        .unsubscribe_events_topics(&info.id, vec![TOPIC_FILES_CHANGED.to_string()])
        .await
        .unwrap();
    assert!(topic_removed.unsubscribed);
    assert_eq!(
        topic_removed.removed_topics,
        vec![TOPIC_FILES_CHANGED.to_string()]
    );

    let all = client.subscribe_events(&info.id).await.unwrap();
    assert_eq!(all.workspace_id, info.id);
    let partial = client
        .unsubscribe_events_topics(&info.id, vec![TOPIC_GIT_CHANGED.to_string()])
        .await
        .unwrap();
    assert!(!partial.unsubscribed);
    assert_eq!(partial.removed_topics, vec![TOPIC_GIT_CHANGED.to_string()]);
    let unsubscribed = client.unsubscribe_events(&info.id).await.unwrap();
    assert!(unsubscribed.unsubscribed);
    let repeated = client.unsubscribe_events(&info.id).await.unwrap();
    assert!(!repeated.unsubscribed);

    let closed: cob_server_protocol::CloseWorkspaceResult = client
        .request_typed(
            METHOD_WORKSPACE_CLOSE,
            &cob_server_protocol::CloseWorkspaceParams {
                workspace_id: info.id.clone(),
            },
        )
        .await
        .unwrap();
    assert!(closed.closed);

    let missing = client
        .request_typed::<_, cob_server_protocol::FileListing>(
            METHOD_FILES_LIST,
            &ListFilesParams {
                workspace_id: info.id,
                path: String::new(),
                show_hidden: false,
            },
        )
        .await;
    match missing {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::NotFound),
        other => panic!("expected not_found, got {other:?}"),
    }

    connection.client.close().await;
    assert!(wait_exit(&mut connection.child).await.success());
}

#[tokio::test]
async fn files_search_and_find_cancellation_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    // Enough files that a full walk is still running when the reader thread
    // flips the token for the Cancel frame written right after the request.
    write_cancel_search_fixture(&workspace, 60, 50);
    let state_dir = dir.path().join(".cobdeck");
    let mut command = server_command(&state_dir, 60_000);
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
    stdin.write_all(&frame_line(&hello)).await.unwrap();
    stdin.flush().await.unwrap();
    assert!(matches!(
        read_server_message(&mut lines).await,
        ServerMessage::Welcome { .. }
    ));

    let open = ClientMessage::Request {
        id: 1,
        method: METHOD_WORKSPACE_OPEN.into(),
        params: serde_json::to_value(OpenWorkspaceParams {
            root: workspace.to_string_lossy().into_owned(),
        })
        .unwrap(),
    };
    stdin.write_all(&frame_line(&open)).await.unwrap();
    stdin.flush().await.unwrap();
    let info: WorkspaceInfo =
        serde_json::from_value(read_response(&mut lines, 1).await.unwrap()).unwrap();

    // Request + Cancel back-to-back without waiting for the response.
    let search = ClientMessage::Request {
        id: 2,
        method: METHOD_FILES_SEARCH.into(),
        params: serde_json::to_value(FilesSearchParams {
            workspace_id: info.id.clone(),
            query: "zzz_absent_token".into(),
            options: SearchOptionsParams::default(),
        })
        .unwrap(),
    };
    let mut batch = frame_line(&search);
    batch.extend(frame_line(&ClientMessage::Cancel { id: 2 }));
    stdin.write_all(&batch).await.unwrap();
    stdin.flush().await.unwrap();
    let error = read_response(&mut lines, 2).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Cancelled);

    // The connection keeps serving after a cancelled search.
    let health = ClientMessage::Request {
        id: 3,
        method: "health".into(),
        params: serde_json::json!({}),
    };
    stdin.write_all(&frame_line(&health)).await.unwrap();
    stdin.flush().await.unwrap();
    let health = read_response(&mut lines, 3).await.unwrap();
    assert_eq!(health["status"], "ok");

    let echo = ClientMessage::Request {
        id: 4,
        method: "echo".into(),
        params: cob_server_protocol::echo_params(serde_json::json!({"k": 1})),
    };
    stdin.write_all(&frame_line(&echo)).await.unwrap();
    stdin.flush().await.unwrap();
    let echo = read_response(&mut lines, 4).await.unwrap();
    assert_eq!(echo["payload"], serde_json::json!({"k": 1}));

    // Cancelling an unknown id has no effect on the connection.
    stdin
        .write_all(&frame_line(&ClientMessage::Cancel { id: 777 }))
        .await
        .unwrap();
    let health = ClientMessage::Request {
        id: 5,
        method: "health".into(),
        params: serde_json::json!({}),
    };
    stdin.write_all(&frame_line(&health)).await.unwrap();
    stdin.flush().await.unwrap();
    let health = read_response(&mut lines, 5).await.unwrap();
    assert_eq!(health["status"], "ok");

    // An uncancelled search still returns hits.
    let search = ClientMessage::Request {
        id: 6,
        method: METHOD_FILES_SEARCH.into(),
        params: serde_json::to_value(FilesSearchParams {
            workspace_id: info.id.clone(),
            query: "needle marker".into(),
            options: SearchOptionsParams::default(),
        })
        .unwrap(),
    };
    stdin.write_all(&frame_line(&search)).await.unwrap();
    stdin.flush().await.unwrap();
    let search: FilesSearchResult =
        serde_json::from_value(read_response(&mut lines, 6).await.unwrap()).unwrap();
    assert!(search.hits.iter().any(|hit| hit.path == "target.txt"));

    // files.find behaves the same way.
    let find = ClientMessage::Request {
        id: 7,
        method: METHOD_FILES_FIND.into(),
        params: serde_json::to_value(FilesFindParams {
            workspace_id: info.id.clone(),
            query: "zzz_absent_token".into(),
            options: SearchOptionsParams::default(),
        })
        .unwrap(),
    };
    let mut batch = frame_line(&find);
    batch.extend(frame_line(&ClientMessage::Cancel { id: 7 }));
    stdin.write_all(&batch).await.unwrap();
    stdin.flush().await.unwrap();
    let error = read_response(&mut lines, 7).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Cancelled);

    let find = ClientMessage::Request {
        id: 8,
        method: METHOD_FILES_FIND.into(),
        params: serde_json::to_value(FilesFindParams {
            workspace_id: info.id.clone(),
            query: "target".into(),
            options: SearchOptionsParams::default(),
        })
        .unwrap(),
    };
    stdin.write_all(&frame_line(&find)).await.unwrap();
    stdin.flush().await.unwrap();
    let find: FilesFindResult =
        serde_json::from_value(read_response(&mut lines, 8).await.unwrap()).unwrap();
    assert!(find.hits.iter().any(|hit| hit.path == "target.txt"));

    stdin
        .write_all(&frame_line(&ClientMessage::Goodbye))
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    assert_eq!(
        read_server_message(&mut lines).await,
        ServerMessage::Goodbye
    );
    drop(stdin);
    let status = wait_exit(&mut child).await;
    assert!(status.success());
}

#[tokio::test]
async fn long_search_serves_health_first_and_honours_cancel_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    // Large enough that the walk is still running while health is answered
    // and the Cancel frame arrives, yet below the default 5000-file search
    // cap so the final uncancelled search still reaches target.txt.
    write_cancel_search_fixture(&workspace, 90, 50);
    let state_dir = dir.path().join(".cobdeck");
    let mut command = server_command(&state_dir, 60_000);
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
    stdin.write_all(&frame_line(&hello)).await.unwrap();
    stdin.flush().await.unwrap();
    assert!(matches!(
        read_server_message(&mut lines).await,
        ServerMessage::Welcome { .. }
    ));

    let open = ClientMessage::Request {
        id: 1,
        method: METHOD_WORKSPACE_OPEN.into(),
        params: serde_json::to_value(OpenWorkspaceParams {
            root: workspace.to_string_lossy().into_owned(),
        })
        .unwrap(),
    };
    stdin.write_all(&frame_line(&open)).await.unwrap();
    stdin.flush().await.unwrap();
    let info: WorkspaceInfo =
        serde_json::from_value(read_response(&mut lines, 1).await.unwrap()).unwrap();

    // Queue a slow search and a health request back-to-back. The connection
    // must answer health while the search runs on its worker thread, so the
    // next response frame read is health, not the search.
    let search = ClientMessage::Request {
        id: 10,
        method: METHOD_FILES_SEARCH.into(),
        params: serde_json::to_value(FilesSearchParams {
            workspace_id: info.id.clone(),
            query: "zzz_absent_token".into(),
            options: SearchOptionsParams::default(),
        })
        .unwrap(),
    };
    let health = ClientMessage::Request {
        id: 11,
        method: "health".into(),
        params: serde_json::json!({}),
    };
    let mut batch = frame_line(&search);
    batch.extend(frame_line(&health));
    stdin.write_all(&batch).await.unwrap();
    stdin.flush().await.unwrap();
    let health = read_response(&mut lines, 11).await.unwrap();
    assert_eq!(health["status"], "ok");

    // Cancel the still-running search: its response is `cancelled`.
    stdin
        .write_all(&frame_line(&ClientMessage::Cancel { id: 10 }))
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    let error = read_response(&mut lines, 10).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Cancelled);

    // Cancelling an unknown id has no effect on the connection.
    let mut batch = frame_line(&ClientMessage::Cancel { id: 777 });
    batch.extend(frame_line(&ClientMessage::Request {
        id: 12,
        method: "health".into(),
        params: serde_json::json!({}),
    }));
    stdin.write_all(&batch).await.unwrap();
    stdin.flush().await.unwrap();
    let health = read_response(&mut lines, 12).await.unwrap();
    assert_eq!(health["status"], "ok");

    // A normal search after the cancellation still returns hits.
    let search = ClientMessage::Request {
        id: 13,
        method: METHOD_FILES_SEARCH.into(),
        params: serde_json::to_value(FilesSearchParams {
            workspace_id: info.id.clone(),
            query: "needle marker".into(),
            options: SearchOptionsParams::default(),
        })
        .unwrap(),
    };
    stdin.write_all(&frame_line(&search)).await.unwrap();
    stdin.flush().await.unwrap();
    let search: FilesSearchResult =
        serde_json::from_value(read_response(&mut lines, 13).await.unwrap()).unwrap();
    assert!(search.hits.iter().any(|hit| hit.path == "target.txt"));

    stdin
        .write_all(&frame_line(&ClientMessage::Goodbye))
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    assert_eq!(
        read_server_message(&mut lines).await,
        ServerMessage::Goodbye
    );
    drop(stdin);
    let status = wait_exit(&mut child).await;
    assert!(status.success());
}

#[tokio::test]
async fn files_search_and_git_mutations_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    std::fs::create_dir_all(workspace.join("src")).unwrap();
    std::fs::write(
        workspace.join("src/main.rs"),
        "fn main() {\n    let greeting = \"hello\";\n}\n",
    )
    .unwrap();
    std::fs::write(workspace.join("readme.md"), "Hello\n").unwrap();
    run_git(&workspace, &["init"]);
    run_git(&workspace, &["config", "user.email", "test@example.com"]);
    run_git(&workspace, &["config", "user.name", "Test"]);
    run_git(&workspace, &["config", "core.autocrlf", "false"]);
    run_git(&workspace, &["add", "."]);
    run_git(&workspace, &["commit", "-m", "initial"]);

    let state_dir = dir.path().join(".cobdeck");
    let mut connection = connect_command(
        &mut server_command(&state_dir, 1000),
        ClientIdentity::default(),
    )
    .await
    .expect("handshake");
    let client = &connection.client;
    let info: WorkspaceInfo = client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: workspace.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();

    let search: FilesSearchResult = client
        .request_typed(
            METHOD_FILES_SEARCH,
            &FilesSearchParams {
                workspace_id: info.id.clone(),
                query: "hello".into(),
                options: SearchOptionsParams::default(),
            },
        )
        .await
        .unwrap();
    assert!(
        search
            .hits
            .iter()
            .any(|hit| hit.path == "src/main.rs" && hit.line == 2)
    );
    assert!(search.hits.iter().any(|hit| hit.path == "readme.md"));

    let mut regex_options = SearchOptionsParams::default();
    regex_options.regex = true;
    let invalid = client
        .request_typed::<_, FilesSearchResult>(
            METHOD_FILES_SEARCH,
            &FilesSearchParams {
                workspace_id: info.id.clone(),
                query: "(".into(),
                options: regex_options,
            },
        )
        .await;
    match invalid {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::InvalidParams),
        other => panic!("expected invalid_params, got {other:?}"),
    }

    let find: FilesFindResult = client
        .request_typed(
            METHOD_FILES_FIND,
            &FilesFindParams {
                workspace_id: info.id.clone(),
                query: "main".into(),
                options: SearchOptionsParams::default(),
            },
        )
        .await
        .unwrap();
    assert!(find.hits.iter().any(|hit| hit.path == "src/main.rs"));

    std::fs::write(workspace.join("readme.md"), "Hello\nworld\n").unwrap();
    std::fs::write(workspace.join("note.txt"), "note\n").unwrap();

    let staged: cob_server_protocol::OperationResult = client
        .request_typed(
            METHOD_GIT_STAGE,
            &GitPathsParams {
                workspace_id: info.id.clone(),
                paths: Vec::new(),
                all: true,
                idempotency_key: None,
            },
        )
        .await
        .unwrap();
    assert!(staged.ok);
    let status: cob_server_protocol::GitStatusResult = client
        .request_typed(
            METHOD_GIT_STATUS,
            &cob_server_protocol::GitStatusParams {
                workspace_id: info.id.clone(),
            },
        )
        .await
        .unwrap();
    assert!(
        status
            .files
            .iter()
            .any(|file| file.path == "readme.md" && file.index == 'M' && file.staged)
    );
    assert!(
        status
            .files
            .iter()
            .any(|file| file.path == "note.txt" && file.index == 'A' && file.staged)
    );

    let unstaged: cob_server_protocol::OperationResult = client
        .request_typed(
            METHOD_GIT_UNSTAGE,
            &GitPathsParams {
                workspace_id: info.id.clone(),
                paths: vec!["note.txt".into()],
                all: false,
                idempotency_key: None,
            },
        )
        .await
        .unwrap();
    assert!(unstaged.ok);
    let status: cob_server_protocol::GitStatusResult = client
        .request_typed(
            METHOD_GIT_STATUS,
            &cob_server_protocol::GitStatusParams {
                workspace_id: info.id.clone(),
            },
        )
        .await
        .unwrap();
    assert!(
        status
            .files
            .iter()
            .any(|file| file.path == "note.txt" && file.kind == "untracked")
    );

    let empty_message = client
        .request_typed::<_, GitCommitResult>(
            METHOD_GIT_COMMIT,
            &GitCommitParams {
                workspace_id: info.id.clone(),
                message: "   ".into(),
                amend: false,
                all: false,
                sign_off: false,
                no_verify: false,
                allow_empty: false,
                idempotency_key: None,
            },
        )
        .await;
    match empty_message {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::InvalidParams),
        other => panic!("expected invalid_params, got {other:?}"),
    }

    let commit_params = GitCommitParams {
        workspace_id: info.id.clone(),
        message: "update readme".into(),
        amend: false,
        all: false,
        sign_off: false,
        no_verify: false,
        allow_empty: false,
        idempotency_key: Some("commit-1".into()),
    };
    // Hold a real commit inside Git until this same stdio connection has
    // answered both a heartbeat and an RPC. Bound the hook even on test failure.
    let hooks = workspace.join(".git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    run_git(&workspace, &["config", "core.hooksPath", ".git/hooks"]);
    let hook = hooks.join("pre-commit");
    std::fs::write(
        &hook,
        r#"#!/bin/sh
touch .git/entered
i=0
while [ ! -f .git/release ]; do
    i=$((i+1))
    [ "$i" -lt 150 ] || exit 1
    sleep 0.1
done
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let probe = async {
        while !workspace.join(".git/entered").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        client.ping(Duration::from_secs(3)).await.unwrap();
        assert_eq!(client.health().await.unwrap().status, "ok");
    };
    let (commit, checked) = tokio::join!(
        client.request_typed(METHOD_GIT_COMMIT, &commit_params),
        async {
            let checked = timeout(Duration::from_secs(10), probe).await;
            std::fs::write(workspace.join(".git/release"), "").unwrap();
            checked
        }
    );
    checked.expect("ping and health must finish before pre-commit is released");
    let commit: GitCommitResult = commit.unwrap();
    assert_eq!(commit.workspace_id, info.id);
    assert!(!commit.hash.is_empty());
    let replay: GitCommitResult = client
        .request_typed(METHOD_GIT_COMMIT, &commit_params)
        .await
        .unwrap();
    assert_eq!(replay, commit);
    let log_result: cob_server_protocol::GitLogResult = client
        .request_typed(
            METHOD_GIT_LOG,
            &cob_server_protocol::GitLogParams {
                offset: 0,
                workspace_id: info.id.clone(),
                limit: 5,
            },
        )
        .await
        .unwrap();
    assert_eq!(log_result.commits.len(), 2);
    assert_eq!(log_result.commits[0].subject, "update readme");

    let discarded: cob_server_protocol::OperationResult = client
        .request_typed(
            METHOD_GIT_DISCARD,
            &GitDiscardParams {
                workspace_id: info.id.clone(),
                paths: vec!["note.txt".into()],
                staged: false,
                idempotency_key: None,
            },
        )
        .await
        .unwrap();
    assert!(discarded.ok);
    assert!(!workspace.join("note.txt").exists());

    let initial_branch = status.branch.clone();
    let branch_params = GitBranchParams {
        workspace_id: info.id.clone(),
        name: "feature".into(),
        idempotency_key: Some("branch-1".into()),
    };
    let created: cob_server_protocol::OperationResult = client
        .request_typed(METHOD_GIT_BRANCH_CREATE, &branch_params)
        .await
        .unwrap();
    assert!(created.ok);
    let replay_branch: cob_server_protocol::OperationResult = client
        .request_typed(METHOD_GIT_BRANCH_CREATE, &branch_params)
        .await
        .unwrap();
    assert_eq!(replay_branch, created);
    let status: cob_server_protocol::GitStatusResult = client
        .request_typed(
            METHOD_GIT_STATUS,
            &cob_server_protocol::GitStatusParams {
                workspace_id: info.id.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(status.branch, "feature");

    let switched: cob_server_protocol::OperationResult = client
        .request_typed(
            METHOD_GIT_BRANCH_SWITCH,
            &GitBranchParams {
                workspace_id: info.id.clone(),
                name: initial_branch.clone(),
                idempotency_key: None,
            },
        )
        .await
        .unwrap();
    assert!(switched.ok);
    let deleted: cob_server_protocol::OperationResult = client
        .request_typed(
            METHOD_GIT_BRANCH_DELETE,
            &GitBranchDeleteParams {
                workspace_id: info.id.clone(),
                name: "feature".into(),
                force: false,
                idempotency_key: None,
            },
        )
        .await
        .unwrap();
    assert!(deleted.ok);

    let duplicate = client
        .request_typed::<_, cob_server_protocol::OperationResult>(
            METHOD_GIT_BRANCH_CREATE,
            &GitBranchParams {
                workspace_id: info.id.clone(),
                name: initial_branch,
                idempotency_key: None,
            },
        )
        .await;
    match duplicate {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::AlreadyExists),
        other => panic!("expected already_exists, got {other:?}"),
    }

    connection.client.close().await;
    assert!(wait_exit(&mut connection.child).await.success());
}

#[tokio::test]
async fn files_delete_to_trash_and_restore_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    std::fs::create_dir_all(&workspace).unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut connection = connect_command(
        &mut server_command(&state_dir, 1000),
        ClientIdentity::default(),
    )
    .await
    .expect("handshake");
    let client = &connection.client;
    let info: WorkspaceInfo = client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: workspace.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();

    // Permanent delete (trash: false) removes the entry without recycling it.
    std::fs::write(workspace.join("permanent.txt"), "discard me\n").unwrap();
    let deleted: DeleteFileResult = client
        .request_typed(
            METHOD_FILES_DELETE,
            &DeleteFileParams {
                workspace_id: info.id.clone(),
                path: "permanent.txt".into(),
                recursive: false,
                trash: false,
                idempotency_key: None,
            },
        )
        .await
        .unwrap();
    assert!(deleted.ok);
    assert!(!deleted.recycled);
    assert!(!workspace.join("permanent.txt").exists());

    // The host decides whether its trash can take the entry: a normal host
    // reports `recycled`, while a host whose `$Recycle.Bin` is not writable
    // fails closed with `unsupported` and leaves the original untouched.
    std::fs::write(workspace.join("trashed.txt"), "keep me\n").unwrap();
    let trashed = client
        .request_typed::<_, DeleteFileResult>(
            METHOD_FILES_DELETE,
            &DeleteFileParams {
                workspace_id: info.id.clone(),
                path: "trashed.txt".into(),
                recursive: false,
                trash: true,
                idempotency_key: None,
            },
        )
        .await;
    match trashed {
        Ok(deleted) => {
            assert!(deleted.ok);
            assert!(deleted.recycled);
            assert!(!workspace.join("trashed.txt").exists());

            let restored: cob_server_protocol::OperationResult = client
                .request_typed(
                    METHOD_FILES_RESTORE_TRASH,
                    &RestoreTrashParams {
                        workspace_id: info.id.clone(),
                        path: "trashed.txt".into(),
                    },
                )
                .await
                .unwrap();
            assert!(restored.ok);
            assert_eq!(
                std::fs::read_to_string(workspace.join("trashed.txt")).unwrap(),
                "keep me\n"
            );

            // The entry is no longer in the trash after a successful restore.
            let again = client
                .request_typed::<_, cob_server_protocol::OperationResult>(
                    METHOD_FILES_RESTORE_TRASH,
                    &RestoreTrashParams {
                        workspace_id: info.id.clone(),
                        path: "trashed.txt".into(),
                    },
                )
                .await;
            match again {
                Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::NotFound),
                other => panic!("expected not_found, got {other:?}"),
            }
        }
        Err(ClientError::Protocol(error)) => {
            assert_eq!(error.code, ErrorCode::Unsupported);
            assert_eq!(
                std::fs::read_to_string(workspace.join("trashed.txt")).unwrap(),
                "keep me\n"
            );
        }
        other => panic!("expected delete result or unsupported error, got {other:?}"),
    }

    // Restoring a path that was never trashed is a structured error and the
    // connection remains usable afterwards.
    let missing = client
        .request_typed::<_, cob_server_protocol::OperationResult>(
            METHOD_FILES_RESTORE_TRASH,
            &RestoreTrashParams {
                workspace_id: info.id.clone(),
                path: "never-trashed.txt".into(),
            },
        )
        .await;
    match missing {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::NotFound),
        other => panic!("expected not_found, got {other:?}"),
    }
    let health: serde_json::Value = client
        .request_typed("health", &serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");

    connection.client.close().await;
    assert!(wait_exit(&mut connection.child).await.success());
}

#[tokio::test]
async fn long_git_status_cancel_and_followup_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    // Large dirty repository: `git.status` cannot finish before the Cancel
    // frame that follows its Request in the same write is handled.
    write_cancel_git_status_fixture(&workspace, 60, 50);

    let state_dir = dir.path().join(".cobdeck");
    let mut command = server_command(&state_dir, 60_000);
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
    stdin.write_all(&frame_line(&hello)).await.unwrap();
    stdin.flush().await.unwrap();
    assert!(matches!(
        read_server_message(&mut lines).await,
        ServerMessage::Welcome { .. }
    ));

    let open = ClientMessage::Request {
        id: 1,
        method: METHOD_WORKSPACE_OPEN.into(),
        params: serde_json::to_value(OpenWorkspaceParams {
            root: workspace.to_string_lossy().into_owned(),
        })
        .unwrap(),
    };
    stdin.write_all(&frame_line(&open)).await.unwrap();
    stdin.flush().await.unwrap();
    let info: WorkspaceInfo =
        serde_json::from_value(read_response(&mut lines, 1).await.unwrap()).unwrap();

    // Request followed by Cancel in one write: stream order lets the reader
    // flag the cancel while the background Git query is still running.
    let mut batch = frame_line(&ClientMessage::Request {
        id: 10,
        method: METHOD_GIT_STATUS.into(),
        params: serde_json::to_value(cob_server_protocol::GitStatusParams {
            workspace_id: info.id.clone(),
        })
        .unwrap(),
    });
    batch.extend(frame_line(&ClientMessage::Cancel { id: 10 }));
    stdin.write_all(&batch).await.unwrap();
    stdin.flush().await.unwrap();
    let error = read_response(&mut lines, 10).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Cancelled);

    // Cancelling an unknown id leaves the connection serving normally.
    let mut batch = frame_line(&ClientMessage::Cancel { id: 999 });
    batch.extend(frame_line(&ClientMessage::Request {
        id: 11,
        method: METHOD_GIT_STATUS.into(),
        params: serde_json::to_value(cob_server_protocol::GitStatusParams {
            workspace_id: info.id.clone(),
        })
        .unwrap(),
    }));
    stdin.write_all(&batch).await.unwrap();
    stdin.flush().await.unwrap();
    let status: cob_server_protocol::GitStatusResult =
        serde_json::from_value(read_response(&mut lines, 11).await.unwrap()).unwrap();
    assert!(status.is_repo);
    assert!(status.files.iter().any(|file| {
        file.path.ends_with("file00.txt")
            && file.path.starts_with("bucket00")
            && file.worktree == 'M'
    }));
    assert!(
        status
            .files
            .iter()
            .any(|file| file.path == "untracked.txt" && file.kind == "untracked")
    );

    let log_request = frame_line(&ClientMessage::Request {
        id: 12,
        method: METHOD_GIT_LOG.into(),
        params: serde_json::to_value(cob_server_protocol::GitLogParams {
            offset: 0,
            workspace_id: info.id.clone(),
            limit: 5,
        })
        .unwrap(),
    });
    stdin.write_all(&log_request).await.unwrap();
    stdin.flush().await.unwrap();
    let log: cob_server_protocol::GitLogResult =
        serde_json::from_value(read_response(&mut lines, 12).await.unwrap()).unwrap();
    assert_eq!(log.commits.len(), 1);
    assert_eq!(log.commits[0].subject, "initial");

    // No late second response for the cancelled id 10 is left in the stream:
    // the next frame is the Goodbye reply.
    stdin
        .write_all(&frame_line(&ClientMessage::Goodbye))
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    assert_eq!(
        read_server_message(&mut lines).await,
        ServerMessage::Goodbye
    );
    drop(stdin);
    let status = wait_exit(&mut child).await;
    assert!(status.success());
}
