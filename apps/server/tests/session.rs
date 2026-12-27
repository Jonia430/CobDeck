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

/// Launch the installed CLI in a temporary project with isolated configuration.
#[tokio::test]
#[ignore = "set COBDECK_TEST_AGENT to codex, claude or opencode to launch its TUI"]
async fn installed_agent_discovery_and_attribution() -> anyhow::Result<()> {
    let name = std::env::var("COBDECK_TEST_AGENT")?;
    anyhow::ensure!(matches!(name.as_str(), "codex" | "claude" | "opencode"));
    let dir = tempfile::tempdir()?;
    std::fs::create_dir(dir.path().join("codex"))?;
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_cobdeck-server"));
    command
        .arg("--stdio")
        .arg("--state-dir")
        .arg(dir.path().join("state"))
        .env("CODEX_HOME", dir.path().join("codex"))
        .env("CLAUDE_CONFIG_DIR", dir.path().join("claude"))
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env("XDG_DATA_HOME", dir.path().join("data"));
    let mut conn = connect_command(&mut command, ClientIdentity::default()).await?;
    let client = &conn.client;
    let registry = client.agent_discover().await?;
    for a in registry
        .agents
        .iter()
        .filter(|a| matches!(a.id.as_str(), "codex" | "claude" | "opencode"))
    {
        eprintln!("{} {:?} {:?}", a.id, a.health, a.version);
    }
    anyhow::ensure!(
        registry.agents.iter().any(|a| a.id == name
            && a.installed
            && a.health == cob_server_protocol::AgentHealthDto::Ok),
        "CLI absent or version probe failed"
    );
    let shell = client
        .session_create(&SessionCreateParams {
            cwd: Some(dir.path().display().to_string()),
            label: Some("test".into()),
            cols: 100,
            rows: 32,
            scrollback: None,
        })
        .await?
        .session;
    eprintln!("test shell pid {:?}", shell.shell_pid);
    let id = &shell.session_id;
    // Wait for the shell prompt so PSReadLine initialization cannot discard
    // input sent immediately after session.create.
    let mut terminal = client
        .attach_session(
            &SessionAttachParams {
                session_id: id.clone(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await?;
    timeout(Duration::from_secs(10), async {
        while terminal.frame().visible_text().trim().is_empty() {
            terminal.recv().await?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    // Keep draining the projection during startup as a desktop client does.
    let until = tokio::time::Instant::now() + Duration::from_millis(700);
    while let Ok(event) = tokio::time::timeout_at(until, terminal.recv()).await {
        event?;
    }
    let executable = if cfg!(windows)
        && registry.agents.iter().any(|a| {
            a.id == name
                && a.path
                    .as_ref()
                    .is_some_and(|p| p.to_ascii_lowercase().ends_with(".cmd"))
        }) {
        format!("{name}.cmd")
    } else {
        name.clone()
    };
    client
        .session_input(
            id,
            SessionInput::bytes(format!("{executable}\r").as_bytes()),
        )
        .await?;
    let mut detected = false;
    for _ in 0..32 {
        let until = tokio::time::Instant::now() + Duration::from_millis(500);
        while let Ok(event) = tokio::time::timeout_at(until, terminal.recv()).await {
            event?;
        }
        let snapshot = client.agent_snapshot(id).await?;
        if snapshot.agent.is_some_and(|a| a.id == name) {
            if !detected || !snapshot.program_status.is_empty() {
                eprintln!(
                    "{name} detected, status {:?}, OSC records {}",
                    snapshot.status,
                    snapshot.program_status.len()
                );
            }
            detected = true;
            if !snapshot.program_status.is_empty() {
                break;
            }
        }
    }
    if !detected {
        let screen = terminal.frame().visible_text().to_lowercase();
        for marker in [
            "error",
            "permission",
            "not recognized",
            "failed",
            "codex",
            "welcome",
            "login",
            "sign in",
            "update",
            "ps ",
            "cmd",
            "trust",
        ] {
            if screen.contains(marker) {
                eprintln!("terminal marker: {marker}");
            }
        }
    }
    drop(terminal);
    client.session_close(id).await?;
    conn.client.close().await;
    anyhow::ensure!(
        timeout(Duration::from_secs(5), conn.child.wait())
            .await??
            .success()
    );
    anyhow::ensure!(detected, "agent not attributed");
    Ok(())
}
