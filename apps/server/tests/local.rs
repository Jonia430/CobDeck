//! Real desktop-owned process. Use stdin EOF for cleanup, including on panic.
use std::path::Path;
use std::time::Duration;

use cob_server_client::LocalServer;
use cob_server_protocol::*;
use tokio::process::Command;
use tokio::time::{sleep, timeout};

async fn launch(root: &Path) -> Result<LocalServer, cob_server_client::ClientError> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cobdeck-server"));
    cmd.current_dir(root);
    let server = LocalServer::launch(&mut cmd, root).await?;
    eprintln!("desktop test child {} in {}", server.pid(), root.display());
    Ok(server)
}

#[tokio::test]
async fn local_child_has_one_owner_independent_connections_and_durable_tree() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let workspace = root.join("work");
    std::fs::create_dir(&workspace).unwrap();
    let mut child = launch(root).await.unwrap();
    let first = child.connect().await.unwrap();
    assert!(first.is_local());
    assert!(launch(root).await.is_err(), "two owners for one state root");
    let second = child.connect().await.unwrap();
    let mut events = second.event_receiver().await;
    assert!(second.attach_tree().await.unwrap().workspaces.is_empty());
    let info: WorkspaceInfo = first
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams {
                root: workspace.display().to_string(),
            },
        )
        .await
        .unwrap();
    let event = timeout(Duration::from_secs(4), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.topic, TOPIC_TREE_CHANGED);
    let snapshot: SessionSnapshot = serde_json::from_value(event.payload).unwrap();
    assert_eq!(snapshot.workspaces[0].id, info.id);
    let mut layout = cob_layout::Layout::new();
    layout.add_tab(cob_layout::TabLayout::new("t", "one", "p"));
    let update = TreeUpdate {
        workspace_id: info.id.clone(),
        expected_revision: 0,
        layout: WorkspaceLayout {
            layout,
            panes: [("p".to_string(), PaneRecord::editor("a", "a.txt"))].into(),
        },
    };
    assert_eq!(first.update_tree(&update).await.unwrap(), 1);
    assert!(matches!(
        second.update_tree(&update).await,
        Err(cob_server_client::ClientError::Protocol(ProtocolError {
            code: ErrorCode::Conflict,
            ..
        }))
    ));
    first.close().await;
    second.health().await.unwrap();
    let again = child.connect().await.unwrap();
    assert_eq!(
        again.attach_tree().await.unwrap().workspaces[0].layout,
        Some(update.layout.clone())
    );
    // Even a client left open cannot prevent exit after owner EOF.
    assert!(
        timeout(Duration::from_secs(5), child.shutdown())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert!(!root.join("local-server/state/server.lock").exists());
    let mut restarted = launch(root).await.unwrap();
    let client = restarted.connect().await.unwrap();
    assert_eq!(
        client.attach_tree().await.unwrap().workspaces[0].layout,
        Some(update.layout)
    );
    drop(restarted);
    timeout(Duration::from_secs(5), async {
        while !client.is_closed() || root.join("local-server/state/server.lock").exists() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("owner disappearing should close the pipe and release the lock");
}

#[tokio::test]
async fn local_pty_projects_input_search_copy_and_explicit_resize() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut owner = launch(root).await.unwrap();
    let first = owner.connect().await.unwrap();
    let second = owner.connect().await.unwrap();
    let launch = SessionLaunch {
        params: SessionCreateParams {
            cwd: Some(root.display().to_string()),
            label: None,
            cols: 100,
            rows: 20,
            scrollback: Some(1000),
        },
        control: Some(LocalControl {
            endpoint: "127.0.0.1:45123".parse().unwrap(),
            token: "test-only-credential".into(),
            pane_id: "ipc_pane_ready".into(),
            exe: std::env::current_exe().unwrap().display().to_string(),
        }),
    };
    let created = first.session_create_local(&launch).await.unwrap().session;
    let id = &created.session_id;
    let params = SessionAttachParams {
        session_id: id.clone(),
        last_acked_seq: None,
        generation: None,
    };
    let mut pane = first.attach_session(&params, None).await.unwrap();
    assert!(
        second
            .terminal_view(id, TerminalViewAction::Focus { focused: true })
            .await
            .is_err()
    );
    let mirror = second.attach_session(&params, None).await.unwrap();
    assert_eq!(mirror.frame().cols, 100);
    assert_eq!(mirror.frame().rows, 20);
    let mut clipboard = second
        .events_matching(|event| {
            event.topic == TOPIC_SESSION_EVENT && event.payload.to_string().contains("clipboard")
        })
        .await;
    let agent = first.watch_agent(id).await.unwrap();
    assert_eq!(agent.snapshot().session_id, *id);
    first.agent_seen(id).await.unwrap();
    // The sentinel is not sent as input. Only a correctly injected environment
    // can produce it on the authoritative PTY.
    #[cfg(windows)]
    let command = if created.label == "Command Prompt" {
        "echo %COBDECK_PANE_ID%\r"
    } else {
        "echo $env:COBDECK_PANE_ID\r"
    };
    #[cfg(not(windows))]
    let command = "echo $COBDECK_PANE_ID\r";
    first
        .session_input(id, SessionInput::bytes(command.as_bytes()))
        .await
        .unwrap();
    timeout(Duration::from_secs(20), async {
        while !pane.frame().visible_text().contains("ipc_pane_ready") {
            pane.recv().await.unwrap();
        }
    })
    .await
    .expect("shell did not receive its control environment");
    first.session_ack(id, pane.seq()).await.unwrap();
    let reply = first
        .terminal_view(
            id,
            TerminalViewAction::Search {
                query: "ipc_pane_ready".into(),
                limit: 10,
            },
        )
        .await
        .unwrap();
    let TerminalViewResult::Search { matches, .. } = reply else {
        panic!("search response")
    };
    assert_eq!(matches.len(), 1);
    let hit = &matches[0];
    let bottom = pane.frame().history_size as isize;
    let range = TerminalViewAction::CopyRange {
        start: (bottom + hit.line as isize, hit.start_col),
        end: (bottom + hit.end_line as isize, hit.end_col),
    };
    assert_eq!(
        first.terminal_view(id, range).await.unwrap(),
        TerminalViewResult::Copy {
            text: Some("ipc_pane_ready".into())
        }
    );
    assert!(
        timeout(Duration::from_millis(150), clipboard.recv())
            .await
            .is_err(),
        "another view got our clipboard"
    );
    first.session_resize(id, 88, 18).await.unwrap();
    timeout(Duration::from_secs(5), async {
        while (pane.frame().cols, pane.frame().rows) != (88, 18) {
            pane.recv().await.unwrap();
        }
    })
    .await
    .unwrap();
    first.session_detach(id).await.unwrap();
    assert!(second.session_list().await.unwrap().sessions[0].attached);
    second.session_detach(id).await.unwrap();
    assert!(!second.session_list().await.unwrap().sessions[0].attached);
    let again = owner.connect().await.unwrap();
    let resumed = again.attach_session(&params, None).await.unwrap();
    assert_eq!(resumed.frame().cols, 88);
    again.session_close(id).await.unwrap();
    assert!(again.session_list().await.unwrap().sessions.is_empty());
    assert!(owner.shutdown().await.unwrap().success());
}

#[tokio::test]
async fn transient_file_parents_do_not_pollute_the_local_tree_or_outlive_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut owner = launch(root).await.unwrap();
    let fs = owner.connect().await.unwrap();
    let observer = owner.connect().await.unwrap();
    let path = root.join("outside");
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("note.txt"), b"\xef\xbb\xbffirst\r\n").unwrap();
    let open = OpenWorkspaceParams {
        root: path.display().to_string(),
    };
    let parent: WorkspaceInfo = fs
        .request_typed(METHOD_FILES_OPEN_PARENT, &open)
        .await
        .unwrap();
    let read = FilePathParams {
        workspace_id: parent.id.clone(),
        path: "note.txt".into(),
    };
    let file: FileContent = fs.request_typed(METHOD_FILES_READ, &read).await.unwrap();
    assert_eq!(file.encoding, TextEncoding::Utf8Bom);
    let write = WriteFileParams {
        workspace_id: parent.id.clone(),
        path: read.path.clone(),
        text: "second\n".into(),
        encoding: Some(file.encoding),
        eol: Some(file.eol),
        expected_etag: Some(file.etag),
        force: false,
        idempotency_key: None,
    };
    let _: FileWriteResult = fs.request_typed(METHOD_FILES_WRITE, &write).await.unwrap();
    assert_eq!(
        std::fs::read(path.join("note.txt")).unwrap(),
        b"\xef\xbb\xbfsecond\r\n"
    );
    assert!(
        fs.request_typed::<_, FileWriteResult>(METHOD_FILES_WRITE, &write)
            .await
            .is_err()
    );
    assert!(observer.attach_tree().await.unwrap().workspaces.is_empty());
    let list: ListWorkspacesResult = fs.request_typed(METHOD_WORKSPACE_LIST, &()).await.unwrap();
    assert!(list.workspaces.is_empty());
    let workspace: WorkspaceInfo = observer
        .request_typed(METHOD_WORKSPACE_OPEN, &open)
        .await
        .unwrap();
    assert_ne!(parent.id, workspace.id);
    fs.close().await;
    timeout(Duration::from_secs(3), async {
        while observer
            .request_typed::<_, FileContent>(METHOD_FILES_READ, &read)
            .await
            .is_ok()
        {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        observer.attach_tree().await.unwrap().workspaces[0].id,
        workspace.id
    );
    assert!(owner.shutdown().await.unwrap().success());
}
