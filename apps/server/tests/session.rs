//! End-to-end session RPC and push checks against the real stdio server.

use std::time::Duration;

use cob_server_client::{ClientIdentity, connect_command};
use cob_server_protocol::{
    CAPABILITY_SESSION, CAPABILITY_TERMINAL, METHOD_SESSION_ATTACH, METHOD_SESSION_CLOSE,
    METHOD_SESSION_CREATE, METHOD_SESSION_INPUT, OperationResult, SessionAttachMode,
    SessionAttachParams, SessionAttachResult, SessionCloseParams, SessionCreateParams,
    SessionCreateResult, SessionInput, SessionInputParams, TOPIC_TERMINAL_DELTA,
    TerminalDeltaEnvelope,
};
use tokio::time::timeout;

#[tokio::test]
async fn stdio_session_rpcs_and_delta_push() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join(".cobdeck");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_cobdeck-server"));
    command
        .arg("--stdio")
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("--heartbeat-ms")
        .arg("1000");
    let mut connection = connect_command(&mut command, ClientIdentity::default())
        .await
        .expect("handshake");
    assert!(
        connection
            .welcome
            .capabilities
            .iter()
            .any(|capability| capability == CAPABILITY_SESSION)
    );
    assert!(
        connection
            .welcome
            .capabilities
            .iter()
            .any(|capability| capability == CAPABILITY_TERMINAL)
    );

    let created: SessionCreateResult = connection
        .client
        .request_typed(
            METHOD_SESSION_CREATE,
            &SessionCreateParams {
                cwd: None,
                label: Some("e2e".into()),
                cols: 80,
                rows: 24,
                scrollback: None,
            },
        )
        .await
        .expect("create session");
    let session_id = created.session.session_id.clone();

    let mut events = connection.client.event_receiver().await;
    let attached: SessionAttachResult = connection
        .client
        .request_typed(
            METHOD_SESSION_ATTACH,
            &SessionAttachParams {
                session_id: session_id.clone(),
                last_acked_seq: None,
                generation: None,
            },
        )
        .await
        .expect("attach session");
    assert_eq!(attached.mode, SessionAttachMode::Snapshot);
    assert!(attached.snapshot.is_some());

    let ok: OperationResult = connection
        .client
        .request_typed(
            METHOD_SESSION_INPUT,
            &SessionInputParams {
                session_id: session_id.clone(),
                input: SessionInput::bytes(b"echo cobdeck_e2e_marker\r"),
            },
        )
        .await
        .expect("session input");
    assert!(ok.ok);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            remaining > Duration::ZERO,
            "timed out waiting for delta push"
        );
        match timeout(remaining, events.recv()).await {
            Ok(Some(event)) if event.topic == TOPIC_TERMINAL_DELTA => {
                let envelope: TerminalDeltaEnvelope =
                    serde_json::from_value(event.payload).unwrap();
                assert_eq!(envelope.session_id, session_id);
                assert!(envelope.seq > attached.seq);
                break;
            }
            Ok(Some(_)) => continue,
            other => panic!("event stream ended while waiting for delta: {other:?}"),
        }
    }

    let closed: OperationResult = connection
        .client
        .request_typed(
            METHOD_SESSION_CLOSE,
            &SessionCloseParams {
                session_id: session_id.clone(),
            },
        )
        .await
        .expect("close session");
    assert!(closed.ok);

    connection.client.close().await;
    let status = timeout(Duration::from_secs(5), connection.child.wait())
        .await
        .expect("server did not exit in time")
        .expect("wait for server");
    assert!(status.success(), "server exited with {status:?}");
}
