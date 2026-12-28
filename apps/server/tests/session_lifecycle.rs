//! End-to-end session lifecycle acceptance over the real daemon/attach
//! transport (`--daemon` / `--attach`), not `--stdio`.
//!
//! Numbered tokens prove that output produced in a remote session survives a
//! desktop client disconnect and reattach, that explicit resize pushes a fresh
//! snapshot, and that ack/detach/close semantics hold across connections while
//! the daemon PID stays constant.

mod common;

use std::time::{Duration, Instant};

use cob_server_client::{AttachedSession, ClientError, SessionUpdate};
use cob_server_protocol::{
    ErrorCode, OperationResult, SessionAttachParams, SessionCreateParams, SessionInput,
    TOPIC_TERMINAL_SNAPSHOT, TerminalFrame, TerminalSnapshotEnvelope,
};
use common::*;
use tokio::time::timeout;

const STEP_TIMEOUT: Duration = Duration::from_secs(30);

fn deadline() -> Instant {
    Instant::now() + STEP_TIMEOUT
}

fn terminal_frame_text(frame: &TerminalFrame) -> String {
    let cols = frame.cols as usize;
    let rows = frame.rows as usize;
    let mut text = String::new();
    for row in 0..rows {
        for col in 0..cols {
            let Some(cell) = frame.cells.get(row * cols + col) else {
                continue;
            };
            if cell.spacer {
                continue;
            }
            text.push(cell.ch);
            text.push_str(&cell.zero);
        }
        text.push('\n');
    }
    text
}

/// Wait until the attached mirror frame's visible text contains `token`.
///
/// Only `SessionUpdate::Event(_)` is matched explicitly; every other update is
/// treated as a frame update so this keeps compiling when the client adds new
/// resync variants.
async fn wait_for_token(attached: &mut AttachedSession, token: &str, deadline: Instant) {
    loop {
        if attached.frame().visible_text().contains(token) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!(
                "timed out waiting for token {token}; mirror frame:\n{}",
                attached.frame().visible_text()
            );
        }
        match timeout(remaining, attached.recv()).await {
            Ok(Ok(SessionUpdate::Event(_))) => continue,
            Ok(Ok(_)) => continue,
            Ok(Err(error)) => panic!("attach stream ended while waiting for {token}: {error}"),
            Err(_) => panic!(
                "timed out waiting for token {token}; mirror frame:\n{}",
                attached.frame().visible_text()
            ),
        }
    }
}

#[tokio::test]
async fn daemon_session_lifecycle_survives_disconnect_and_resize() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let workspace = tempfile::tempdir().unwrap();
    let cwd = workspace.path().display().to_string();

    let unique = format!(
        "{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    let token_a = format!("cobdeck_tok_a_{unique}");
    let token_b = format!("cobdeck_tok_b_{unique}");
    let token_c = format!("cobdeck_tok_c_{unique}");
    let label = format!("lifecycle-{unique}");

    let mut daemon = DaemonProcess::start(&state_dir, 60_000).await;
    let daemon_pid = daemon.pid();
    assert_eq!(lock_pid(&state_dir), Some(daemon_pid));
    assert!(pid_alive(daemon_pid), "daemon pid must be alive");

    // Connection A: create the session, receive token_a, acknowledge it, then
    // disconnect gracefully.
    let connection_a = connect_attach(&state_dir, 60_000).await;
    let client_a = &connection_a.client;
    let created = client_a
        .session_create(&SessionCreateParams {
            cwd: Some(cwd),
            label: Some(label.clone()),
            cols: 80,
            rows: 24,
            scrollback: None,
        })
        .await
        .expect("create session");
    let session_id = created.session.session_id.clone();
    assert_eq!(created.session.label, label);
    assert_eq!(created.session.cols, 80);
    assert_eq!(created.session.rows, 24);

    let mut attached_a = client_a
        .attach_session(
            &SessionAttachParams {
                session_id: session_id.clone(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .expect("attach session on connection A");
    assert_eq!(attached_a.session_id(), session_id);
    assert_eq!(attached_a.frame().cols, 80);
    assert_eq!(attached_a.frame().rows, 24);

    let ok: OperationResult = client_a
        .session_input(
            &session_id,
            SessionInput::bytes(format!("echo {token_a}\r").as_bytes()),
        )
        .await
        .expect("input token_a");
    assert!(ok.ok);

    wait_for_token(&mut attached_a, &token_a, deadline()).await;
    let seq_a = attached_a.seq();
    let generation_a = attached_a.generation();
    let frame_a = attached_a.frame().clone();
    assert!(frame_a.visible_text().contains(&token_a));
    let ok: OperationResult = client_a
        .session_ack(&session_id, seq_a)
        .await
        .expect("ack token_a");
    assert!(ok.ok);

    // A request from the sole client still cannot retire a live PTY.
    let ready = client_a
        .request(cob_server_protocol::METHOD_UPGRADE_WHEN_IDLE, serde_json::json!({}))
        .await
        .expect("queue upgrade");
    assert_eq!(ready, false);
    drop(attached_a);
    let status_a = close_attach(connection_a).await;
    assert!(
        status_a.success(),
        "attach A should exit cleanly: {status_a:?}"
    );
    daemon.assert_running();
    assert_eq!(lock_pid(&state_dir), Some(daemon_pid));
    assert!(pid_alive(daemon_pid));

    // Connection B: the session and token_a survive; attempt resume first.
    let connection_b = connect_attach(&state_dir, 60_000).await;
    let client_b = &connection_b.client;
    let listed = client_b.session_list().await.expect("list sessions on B");
    let listed_session = listed
        .sessions
        .iter()
        .find(|session| session.session_id == session_id)
        .expect("session must survive client disconnect");
    assert_eq!(listed_session.label, label);

    let mut attached_b = client_b
        .attach_session(
            &SessionAttachParams {
                session_id: session_id.clone(),
                last_acked_seq: Some(seq_a),
                generation: Some(generation_a),
            },
            Some(frame_a),
        )
        .await
        .expect("reattach session on connection B");
    assert!(
        attached_b.frame().visible_text().contains(&token_a),
        "reattached frame must retain token_a:\n{}",
        attached_b.frame().visible_text()
    );

    let ok: OperationResult = client_b
        .session_input(
            &session_id,
            SessionInput::bytes(format!("echo {token_b}\r").as_bytes()),
        )
        .await
        .expect("input token_b");
    assert!(ok.ok);
    wait_for_token(&mut attached_b, &token_b, deadline()).await;
    let seq_b = attached_b.seq();
    let ok: OperationResult = client_b
        .session_ack(&session_id, seq_b)
        .await
        .expect("ack token_b");
    assert!(ok.ok);

    // Explicit resize: the server pushes a fresh snapshot on
    // `terminal.snapshot`; no client-side resize is involved.
    let mut raw_events = client_b.event_receiver().await;
    let resize_deadline = deadline();
    let ok: OperationResult = client_b
        .session_resize(&session_id, 100, 30)
        .await
        .expect("resize session");
    assert!(ok.ok);

    let pushed = loop {
        let remaining = resize_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for resize terminal.snapshot push");
        }
        match timeout(remaining, raw_events.recv()).await {
            Ok(Some(event)) if event.topic == TOPIC_TERMINAL_SNAPSHOT => {
                let envelope: TerminalSnapshotEnvelope =
                    serde_json::from_value(event.payload).expect("decode snapshot envelope");
                if envelope.session_id == session_id {
                    break envelope;
                }
            }
            Ok(Some(_)) => continue,
            Ok(None) => panic!("event stream ended while waiting for resize snapshot"),
            Err(_) => panic!("timed out waiting for resize terminal.snapshot push"),
        }
    };
    assert_eq!(pushed.session_id, session_id);
    assert_eq!(pushed.snapshot.cols, 100);
    assert_eq!(pushed.snapshot.rows, 30);

    let snapshot = client_b
        .terminal_snapshot(&session_id)
        .await
        .expect("terminal snapshot after resize");
    assert_eq!(snapshot.snapshot.cols, 100);
    assert_eq!(snapshot.snapshot.rows, 30);
    let snapshot_text = terminal_frame_text(&snapshot.snapshot);
    assert!(
        snapshot_text.contains(&token_b),
        "resized snapshot must retain token_b:\n{snapshot_text}"
    );
    let ok: OperationResult = client_b
        .session_ack(&session_id, snapshot.seq)
        .await
        .expect("ack after resize");
    assert!(ok.ok);
    drop(attached_b);

    // Detach keeps the session and its output alive for another attach.
    let ok: OperationResult = client_b
        .session_detach(&session_id)
        .await
        .expect("detach session");
    assert!(ok.ok);
    let listed = client_b
        .session_list()
        .await
        .expect("list sessions after detach");
    assert!(
        listed
            .sessions
            .iter()
            .any(|session| session.session_id == session_id),
        "detach must not end the session: {listed:?}"
    );

    let mut attached_c = client_b
        .attach_session(
            &SessionAttachParams {
                session_id: session_id.clone(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .expect("reattach after detach");
    assert_eq!(attached_c.frame().cols, 100);
    assert_eq!(attached_c.frame().rows, 30);
    assert!(
        attached_c.frame().visible_text().contains(&token_b),
        "reattached frame after detach must retain token_b:\n{}",
        attached_c.frame().visible_text()
    );
    let ok: OperationResult = client_b
        .session_input(
            &session_id,
            SessionInput::bytes(format!("echo {token_c}\r").as_bytes()),
        )
        .await
        .expect("input token_c");
    assert!(ok.ok);
    wait_for_token(&mut attached_c, &token_c, deadline()).await;
    let seq_c = attached_c.seq();
    let ok: OperationResult = client_b
        .session_ack(&session_id, seq_c)
        .await
        .expect("ack token_c");
    assert!(ok.ok);
    drop(attached_c);

    // Close ends the session; the daemon keeps running.
    let ok: OperationResult = client_b
        .session_close(&session_id)
        .await
        .expect("close session");
    assert!(ok.ok);
    let listed = client_b
        .session_list()
        .await
        .expect("list sessions after close");
    assert!(
        !listed
            .sessions
            .iter()
            .any(|session| session.session_id == session_id),
        "closed session must disappear from session.list: {listed:?}"
    );
    match client_b.terminal_snapshot(&session_id).await {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::NotFound),
        other => panic!("expected NotFound after close, got {other:?}"),
    }
    daemon.assert_running();
    assert_eq!(lock_pid(&state_dir), Some(daemon_pid));

    let status_b = close_attach(connection_b).await;
    assert!(
        status_b.success(),
        "attach B should exit cleanly: {status_b:?}"
    );

    // Once the session has been closed, the queued upgrade can retire the daemon.
    daemon.wait_for_retirement();
    let recorded_pid = lock_pid(&state_dir);
    drop(daemon);
    wait_pid_exited(daemon_pid).await;
    if let Some(pid) = recorded_pid {
        assert_eq!(pid, daemon_pid);
        wait_pid_exited(pid).await;
    }
}
#[tokio::test]
async fn shared_daemon_broadcasts_layout_and_detach_to_peer() {
    use cob_server_protocol::*;
    let state = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let daemon = DaemonProcess::start(state.path(), 60_000).await;
    eprintln!("tree daemon pid {}", daemon.pid());
    let a = connect_attach(state.path(), 60_000).await;
    let b = connect_attach(state.path(), 60_000).await;
    a.client.attach_tree().await.unwrap();
    let mut events = b.client.event_receiver().await;
    b.client.attach_tree().await.unwrap();
    let info: WorkspaceInfo = a
        .client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: root.path().display().to_string(),
            },
        )
        .await
        .unwrap();
    let snapshot = b.client.attach_tree().await.unwrap();
    let update = TreeUpdate {
        workspace_id: info.id.clone(),
        expected_revision: snapshot.workspaces[0].revision,
        layout: serde_json::from_value(serde_json::json!({
            "layout":{"tabs":[{"id":"tab","title":"file","root":{"type":"leaf","pane_id":"edit"}}]},
            "panes":{"edit":PaneRecord::editor("main.rs","src/main.rs")}
        }))
        .unwrap(),
    };
    a.client.update_tree(&update).await.unwrap();
    for attached in [true, false] {
        if !attached {
            assert!(a.client.detach_workspace(info.id.clone()).await.unwrap());
        }
        let received = timeout(STEP_TIMEOUT, async {
            loop {
                let e = events.recv().await.unwrap();
                if e.topic == TOPIC_TREE_CHANGED && e.seq > snapshot.revision {
                    let tree: SessionSnapshot = serde_json::from_value(e.payload).unwrap();
                    if tree.workspaces[0].attached == attached {
                        break tree;
                    }
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(
            received.workspaces[0].layout.as_ref(),
            attached.then_some(&update.layout)
        );
        assert!(b.client.update_tree(&update).await.is_err());
    }
    assert!(close_attach(a).await.success());
    assert!(close_attach(b).await.success());
}
