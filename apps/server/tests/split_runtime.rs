//! Exercise actual attach processes, daemon locks and OS children in a fresh root.
mod common;

use cob_server_client::{Client, ClientIdentity, CommandConnection, connect_command};
use cob_server_protocol::*;
use common::*;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

async fn attach(dir: &Path, role: RuntimeRole) -> (Arc<Client>, Child) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cobdeck-server"));
    command
        .arg(role.attach_flag())
        .arg("--state-dir")
        .arg(dir)
        .args(["--session-idle-ttl-seconds", "30"]);
    let path = std::env::var_os("PATH").unwrap_or_default();
    command.env(
        "PATH",
        std::env::join_paths(std::iter::once(dir.to_owned()).chain(std::env::split_paths(&path)))
            .unwrap(),
    );
    let CommandConnection { client, child, .. } = timeout(
        Duration::from_secs(20),
        connect_command(&mut command, ClientIdentity::default()),
    )
    .await
    .unwrap()
    .unwrap();
    (Arc::new(client), child)
}

async fn open(host: &Client, path: &Path) -> WorkspaceInfo {
    host.request_typed(
        METHOD_WORKSPACE_OPEN,
        &OpenWorkspaceParams {
            root: path.display().to_string(),
        },
    )
    .await
    .unwrap()
}

async fn check_files(host: &Client, ws: &WorkspaceInfo) {
    let read: FileContent = host
        .request_typed(
            METHOD_FILES_READ,
            &FilePathParams {
                workspace_id: ws.id.clone(),
                path: "marker".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(read.text, "working");
}

#[tokio::test]
async fn service_replacement_keeps_live_shell_and_rejects_stale_stop() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("marker"), "working").unwrap();
    let (host, mut bridge) = attach(root, RuntimeRole::SessionHost).await;
    let (service, mut first) = attach(root, RuntimeRole::Service).await;
    assert!(host.is_session_host());
    assert!(service.host_status().await.is_err());
    assert!(service.session_list().await.is_err());
    host.bind_service(service).await.unwrap();
    let initial = host.host_status().await.unwrap();
    let pid = lock_pid(&root.join("service")).unwrap();
    assert_eq!(lock_pid(&root.join("host-v1")), Some(initial.pid));
    assert_ne!(pid, initial.pid);
    let info = open(&host, ws.path()).await;
    check_files(&host, &info).await;
    let shell = host
        .session_create(&SessionCreateParams {
            cwd: Some(info.root.clone()),
            label: Some("split-test".into()),
            cols: 90,
            rows: 25,
            scrollback: None,
        })
        .await
        .unwrap()
        .session;
    let session_id = shell.session_id.clone();
    let mut attached = host
        .attach_session(
            &SessionAttachParams {
                session_id: session_id.clone(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .unwrap();

    let (peer, mut other) = attach(root, RuntimeRole::Service).await;
    assert!(!host.stop_service().await.unwrap());
    check_files(&host, &info).await;
    Arc::try_unwrap(peer).ok().unwrap().close().await;
    wait_exit(&mut other).await;
    assert!(host.stop_service().await.unwrap());
    wait_exit(&mut first).await;
    wait_pid_exited(pid).await;
    assert!(host.health().await.is_err());
    assert!(host.stop_host(&initial).await.is_err());
    assert!(pid_alive(initial.pid));

    for token in ["during_stop", "after_restart"] {
        if token == "after_restart" {
            let (service, next) = attach(root, RuntimeRole::Service).await;
            assert_ne!(lock_pid(&root.join("service")), Some(pid));
            host.bind_service(service).await.unwrap();
            check_files(&host, &info).await;
            assert_eq!(open(&host, ws.path()).await.id, info.id);
            assert!(host.health().await.is_ok());
            first = next;
        }
        host.session_input(
            &session_id,
            SessionInput::bytes(format!("echo {token}\r").as_bytes()),
        )
        .await
        .unwrap();
        timeout(Duration::from_secs(15), async {
            while !attached.frame().visible_text().contains(token) {
                attached.recv().await.unwrap();
            }
        })
        .await
        .expect("the same terminal stream should still be live");
        let running = host.session_list().await.unwrap().sessions;
        assert!(
            running
                .iter()
                .any(|s| s.session_id == session_id && s.running && s.shell_pid == shell.shell_pid)
        );
    }
    drop(attached);
    let reviewed = host.host_status().await.unwrap();
    assert_eq!(reviewed.pid, initial.pid);
    assert_eq!(reviewed.terminals.len(), 1);
    assert!(host.stop_host(&reviewed).await.is_err());
    assert!(host.stop_service().await.unwrap());
    wait_exit(&mut first).await;
    let (peer, mut other) = attach(root, RuntimeRole::SessionHost).await;
    assert!(host.stop_host(&reviewed).await.is_err());
    assert!(
        host.stop_host(&host.host_status().await.unwrap())
            .await
            .is_err()
    );
    Arc::try_unwrap(peer).ok().unwrap().close().await;
    wait_exit(&mut other).await;
    host.stop_host(&reviewed).await.unwrap();
    wait_exit(&mut bridge).await;
    wait_pid_exited(initial.pid).await;
    if let Some(pid) = shell.shell_pid {
        wait_pid_exited(pid).await;
    }
}

// A real stdio child with a deterministic Pi protocol. The launch counter
// distinguishes reattaching a live worker from resuming a new process.
fn setup_agent(dir: &Path) {
    let init = r#"{"type":"response","command":"get_state","data":{"sessionId":"test-session"}}"#;
    let reply = r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"still-running"}}"#;
    let done = r#"{"type":"agent_end"}"#;
    #[cfg(windows)]
    std::fs::write(dir.join("pi.cmd"), format!(
        "@echo off\r\necho started>>launches\r\nset /p line=\r\necho {init}\r\nset /p line=\r\nset /p line=\r\n:again\r\nset /p line= || exit /b 0\r\necho {reply}\r\necho {done}\r\ngoto again\r\n"
    )).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("pi");
        std::fs::write(&path, format!(
            "#!/bin/sh\necho started >> launches\nread -r line\necho '{init}'\nread -r line\nread -r line\nwhile read -r line; do echo '{reply}'; echo '{done}'; done\n"
        )).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

async fn chat(
    host: &Client,
    info: &WorkspaceInfo,
    action: ChatAction,
) -> Result<ChatReply, cob_server_client::ClientError> {
    host.request_typed(
        METHOD_CHAT,
        &ChatRequest {
            workspace_id: info.id.clone(),
            handle: "pane1".into(),
            action,
        },
    )
    .await
}

async fn wait_event(
    host: &Client,
    info: &WorkspaceInfo,
    mut reply: ChatReply,
    predicate: impl Fn(&ChatEvent) -> bool,
) {
    timeout(Duration::from_secs(8), async {
        loop {
            for event in &reply.events {
                assert!(
                    !matches!(event, ChatEvent::Error { .. }),
                    "agent error: {event:?}"
                );
                if predicate(event) {
                    return;
                }
            }
            assert!(!reply.closed);
            tokio::time::sleep(Duration::from_millis(30)).await;
            reply = chat(host, info, ChatAction::Read).await.unwrap();
        }
    })
    .await
    .expect("timed out waiting for agent");
}

#[tokio::test]
async fn chat_survives_service_and_client_replacement_with_one_worker() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    setup_agent(root);
    let ws = tempfile::tempdir().unwrap();
    let (host, mut bridge) = attach(root, RuntimeRole::SessionHost).await;
    let (service, mut first) = attach(root, RuntimeRole::Service).await;
    host.bind_service(service).await.unwrap();
    let info = open(&host, ws.path()).await;
    let open = ChatAction::Open {
        agent: "pi".into(),
        resume: None,
    };
    let prompt = ChatAction::Send {
        input: ChatInput::Prompt {
            text: "continue".into(),
        },
    };
    let ready = |event: &ChatEvent| matches!(event, ChatEvent::Ready{session:Some(s),..} if s=="test-session");
    let text = |event: &ChatEvent| matches!(event, ChatEvent::Text{text} if text=="still-running");
    let reply = chat(&host, &info, open.clone()).await.unwrap();
    wait_event(&host, &info, reply, ready).await;
    let initial = host.host_status().await.unwrap();
    assert_eq!(initial.chats.len(), 1);
    assert!(host.stop_service().await.unwrap());
    wait_exit(&mut first).await;
    let reply = chat(&host, &info, prompt.clone()).await.unwrap();
    wait_event(&host, &info, reply, text).await;
    let (peer, mut other) = attach(root, RuntimeRole::SessionHost).await;
    assert!(chat(&peer, &info, open.clone()).await.is_err());
    assert!(chat(&peer, &info, ChatAction::Close).await.is_err());
    Arc::try_unwrap(host).ok().unwrap().close().await;
    wait_exit(&mut bridge).await;
    let (service, mut second) = attach(root, RuntimeRole::Service).await;
    peer.bind_service(service).await.unwrap();
    let reply = chat(&peer, &info, open).await.unwrap();
    wait_event(&peer, &info, reply, ready).await;
    let reply = chat(&peer, &info, prompt).await.unwrap();
    wait_event(&peer, &info, reply, text).await;
    let launches = std::fs::read_to_string(ws.path().join("launches")).unwrap();
    assert_eq!(launches.lines().count(), 1);
    assert_eq!(peer.host_status().await.unwrap(), initial);
    assert!(peer.stop_service().await.unwrap());
    wait_exit(&mut second).await;
    peer.stop_host(&initial).await.unwrap();
    wait_exit(&mut other).await;
    wait_pid_exited(initial.pid).await;
}
