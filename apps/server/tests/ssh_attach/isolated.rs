//! Exercises the same daemon across SSH logins, then across its idle shutdown.
use cob_server_bootstrap::{
    ServerInstall, ServerTransport, ensure_compatible_server, shell_quote,
    test_support::IsolatedHost,
};
use cob_server_client::{Client, ClientError, ClientIdentity};
use cob_server_protocol::*;
use cob_ssh::test_support::real_config;
use serde_json::json;
use std::time::Duration;

pub(super) async fn run() -> anyhow::Result<()> {
    let binary = std::fs::read(std::env::var("COBDECK_REAL_SSH_BINARY")?)?;
    let control = cob_ssh::connect_control(real_config()?).await?.control;
    let host = IsolatedHost::create(&control).await?;
    let result = exercise_remote(&control, &host, binary).await;
    host.cleanup().await?;
    result
}

async fn connect_isolated(
    control: &cob_ssh::SshControl,
    install: &ServerInstall,
) -> anyhow::Result<Client> {
    let stream =
        cob_server_bootstrap::open_stdio_stream_with_ttl(control, install, Some(4)).await?;
    Ok(Client::connect(stream, ClientIdentity::default()).await?.0)
}

async fn prepare_install(
    host: &IsolatedHost<'_>,
    binary: Vec<u8>,
) -> anyhow::Result<ServerInstall> {
    let version = env!("CARGO_PKG_VERSION");
    let transport = host.transport();
    let root = host.root();
    let quoted = shell_quote(root);
    let setup = transport
        .exec(&format!("cd {quoted} && mkdir one two && chmod 500 ."))
        .await?;
    anyhow::ensure!(setup.success);
    let denied = ensure_compatible_server(transport, root, version, |_| {
        Ok::<_, anyhow::Error>(binary.clone())
    })
    .await;
    anyhow::ensure!(
        transport
            .exec(&format!("chmod 700 {quoted}"))
            .await?
            .success
    );
    anyhow::ensure!(
        matches!(denied, Err(ref e) if matches!(e.downcast_ref::<cob_server_bootstrap::BootstrapError>(), Some(cob_server_bootstrap::BootstrapError::CommandFailed { step: "state directory setup", .. }))),
        "expected deployment permission failure"
    );
    let install = ensure_compatible_server(transport, root, version, |_| {
        Ok::<_, anyhow::Error>(binary.clone())
    })
    .await?;
    anyhow::ensure!(install.uploaded);
    let reused = ensure_compatible_server(transport, root, version, |_| {
        anyhow::bail!("unexpected asset read")
    })
    .await?;
    anyhow::ensure!(!reused.uploaded && reused.sha256 == install.sha256);
    eprintln!(
        "deployment permission failure, retry and reuse passed on {:?}",
        install.target
    );
    // Replace just the test binary with an incompatible --info stub.
    transport
        .upload(&install.binary_path, b"#!/bin/sh\necho '{}'\n")
        .await?;
    let path = shell_quote(&install.binary_path);
    anyhow::ensure!(transport.exec(&format!("chmod 700 {path}")).await?.success);
    let mut install =
        ensure_compatible_server(transport, root, version, |_| Ok::<_, anyhow::Error>(binary))
            .await?;
    anyhow::ensure!(install.uploaded && reused.sha256 == install.sha256);
    // Keep the freedesktop trash inside the fixture, including on restart.
    let launcher = format!("{root}/launch");
    transport
        .upload(
            &launcher,
            format!("#!/bin/sh\nexport XDG_DATA_HOME={quoted}/data\nexec {path} \"$@\"\n")
                .as_bytes(),
        )
        .await?;
    anyhow::ensure!(
        transport
            .exec(&format!(
                "chmod 700 {quoted}/launch && mkdir {quoted}/data && touch {quoted}/data/Trash"
            ))
            .await?
            .success
    );
    install.binary_path = launcher;
    Ok(install)
}

async fn exercise_remote(
    control: &cob_ssh::SshControl,
    host: &IsolatedHost<'_>,
    binary: Vec<u8>,
) -> anyhow::Result<()> {
    let install = prepare_install(host, binary).await?;
    let root = host.root();
    let client = connect_isolated(control, &install).await?;
    anyhow::ensure!(client.attach_tree().await?.workspaces.is_empty());
    let open = |name: &str| OpenWorkspaceParams {
        root: format!("{root}/{name}"),
    };
    let first: WorkspaceInfo = client
        .request_typed(METHOD_WORKSPACE_OPEN, &open("one"))
        .await?;
    let second: WorkspaceInfo = client
        .request_typed(METHOD_WORKSPACE_OPEN, &open("two"))
        .await?;
    anyhow::ensure!(first.id != second.id);
    let session = client
        .session_create(&SessionCreateParams {
            cwd: Some(first.root.clone()),
            label: Some("acceptance".into()),
            cols: 100,
            rows: 30,
            scrollback: None,
        })
        .await?
        .session;
    let id = &session.session_id;
    eprintln!("test shell pid {:?}", session.shell_pid);
    let pane =
        PaneRecord::terminal("acceptance", &first.root).with_server_session(id, "acceptance");
    let update = TreeUpdate {
        workspace_id: first.id.clone(),
        expected_revision: 0,
        layout: serde_json::from_value(json!({
            "layout":{"tabs":[{"id":"tab","title":"pty","root":{"type":"leaf","pane_id":"p"}}]},
            "panes":{"p":pane}
        }))?,
    };
    let peer = connect_isolated(control, &install).await?;
    peer.attach_tree().await?;
    client.update_tree(&update).await?;
    anyhow::ensure!(
        matches!(peer.update_tree(&update).await, Err(ClientError::Protocol(e)) if e.code == ErrorCode::Conflict)
    );
    peer.close().await;
    client
        .session_input(
            id,
            SessionInput::bytes(b"sh -c 'sleep 1; printf \"test-%03d\\\\n\" 1 2 3'\r"),
        )
        .await?;
    client.close().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let next_control = cob_ssh::connect_control(real_config()?).await?.control;
    let next = connect_isolated(&next_control, &install).await?;
    let snapshot = next.attach_tree().await?;
    anyhow::ensure!(
        snapshot.workspaces.len() == 2
            && snapshot.workspaces[0].layout.as_ref() == Some(&update.layout)
    );
    let params = SessionAttachParams {
        session_id: id.clone(),
        last_acked_seq: None,
        generation: None,
    };
    let mut mirror = next.attach_session(&params, None).await?;
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let text = mirror.frame().visible_text();
            if text.contains("test-003") {
                let numbered: Vec<_> = text
                    .lines()
                    .map(str::trim)
                    .filter(|line| line.starts_with("test-"))
                    .collect();
                anyhow::ensure!(numbered == ["test-001", "test-002", "test-003"]);
                break Ok::<_, anyhow::Error>(());
            }
            mirror.recv().await?;
        }
    })
    .await??;
    drop(mirror);
    next.session_detach(id).await?;
    next.detach_workspace(first.id.clone()).await?;
    let detached = next.attach_tree().await?;
    anyhow::ensure!(detached.workspaces[0].layout.is_none() && detached.workspaces[1].attached);
    let reopened: WorkspaceInfo = next
        .request_typed(METHOD_WORKSPACE_OPEN, &open("one"))
        .await?;
    anyhow::ensure!(
        reopened.id == first.id
            && next.attach_tree().await?.workspaces[0].layout.as_ref() == Some(&update.layout)
    );
    eprintln!("peer conflict, numbered output, reconnect, isolation and reopen passed");
    check_remote_files(&next, host.transport(), &shell_quote(root), &second.id).await?;
    check_osc_reply(&next, id, &first.id).await?;
    check_agent(&next, id, control, host, &install).await?;
    check_restart(next, &second.id, control, host, &install).await
}

// A separate protocol fixture keeps CLI-specific behavior out of this check.
// Capture the actual PTY response without exposing any user terminal output.
async fn check_osc_reply(client: &Client, id: &str, workspace: &str) -> anyhow::Result<()> {
    let expected =
        b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";
    let script = format!(
        r#"set -e
saved=$(stty -g)
trap 'stty "$saved"' EXIT
stty -echo -icanon min 0 time 30
printf '\033]7501;?\007'
dd bs=1 count={} of=reply.tmp 2>/dev/null
stty "$saved"
mv reply.tmp reply.bin
"#,
        expected.len()
    );
    client
        .upload_bytes(workspace, "query.sh", script.as_bytes(), None, false)
        .await?;
    client
        .session_input(id, SessionInput::bytes(b"sh ./query.sh\r"))
        .await?;
    let reply = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match client.download_bytes(workspace, "reply.bin").await {
                Err(ClientError::Protocol(e)) if e.code == ErrorCode::NotFound => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                result => return result,
            }
        }
    })
    .await??;
    anyhow::ensure!(
        decode_file_bytes(&reply.data)? == expected,
        "OSC capability response mismatch"
    );
    eprintln!("OSC 7501 capability query round-tripped through the remote PTY");
    Ok(())
}

async fn check_agent(
    next: &Client,
    id: &str,
    control: &cob_ssh::SshControl,
    host: &IsolatedHost<'_>,
    install: &ServerInstall,
) -> anyhow::Result<()> {
    let transport = host.transport();
    let quoted = shell_quote(host.root());
    let discovered = next.agent_discover().await?;
    for a in discovered
        .agents
        .iter()
        .filter(|a| matches!(a.id.as_str(), "claude" | "codex" | "opencode"))
    {
        eprintln!("agent {} {:?} {:?}", a.id, a.health, a.version);
    }
    if std::env::var("COBDECK_REAL_SSH_CLAUDE").as_deref() == Ok("1") {
        next.session_input(id, SessionInput::bytes(b"claude\r"))
            .await?;
        let mut detected = false;
        for _ in 0..24 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let snap = next.agent_snapshot(id).await?;
            if snap.agent.as_ref().is_some_and(|a| a.id == "claude")
                && !snap.program_status.is_empty()
            {
                detected = true;
                eprintln!(
                    "Claude detected, status {:?}, OSC records {}",
                    snap.status,
                    snap.program_status.len()
                );
                break;
            }
        }
        anyhow::ensure!(detected, "Claude not detected");
        let fresh = connect_isolated(control, install).await?;
        let snapshot = fresh.agent_snapshot(id).await?;
        anyhow::ensure!(snapshot.agent.is_some() && !snapshot.program_status.is_empty());
        // A prompt may disappear while the CLI is starting up. Respond to
        // the current snapshot right away, never to an earlier observation.
        if let Some(pending) = snapshot.pending.first() {
            let reply = fresh
                .agent_respond(id, &pending.id, SessionInput::bytes(b"\x1b"))
                .await?;
            anyhow::ensure!(!reply.snapshot.pending.iter().any(|p| p.id == pending.id));
            eprintln!("agent.respond sent Escape to pending interaction");
        }
        // Measure the isolated daemon only, without sending an Agent task.
        let timing = transport
            .exec(&format!(
                r#"pid=$(sed -n 's/^pid=//p' {quoted}/.cobdeck/state/server.lock)
ticks() {{ awk '{{print $14+$15}}' /proc/$pid/stat; }}
start=$(ticks) && sleep 3 && end=$(ticks) && echo "$((end-start)) $(getconf CLK_TCK)""#
            ))
            .await?;
        if timing.success {
            eprintln!(
                "3s daemon CPU ticks and clock rate: {}",
                timing.stdout.trim()
            );
        }
        fresh.agent_seen(id).await?;
        tokio::time::timeout(Duration::from_secs(3), async {
            while fresh.agent_snapshot(id).await?.finished_unread {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        fresh.close().await;
    }
    Ok(())
}

async fn check_restart(
    next: Client,
    workspace: &str,
    control: &cob_ssh::SshControl,
    host: &IsolatedHost<'_>,
    install: &ServerInstall,
) -> anyhow::Result<()> {
    // Leave the PTY registered. Idle exit must reclaim the process, retain
    // its layout without an ID and preserve unexpired transfer checkpoints.
    let upload = next
        .upload_begin(&UploadBeginParams {
            workspace_id: workspace.to_owned(),
            path: "partial".into(),
            size: Some(6),
            expected_etag: None,
            force: false,
            idempotency_key: None,
        })
        .await?;
    next.upload_chunk(&upload.upload_id, 0, b"abc", None)
        .await?;
    let download = next
        .download_begin(&DownloadBeginParams {
            workspace_id: workspace.to_owned(),
            path: "file".into(),
        })
        .await?;
    let prefix = next.download_chunk(&download.download_id, 0, 2).await?;
    next.close().await;
    host.wait_for_idle_exit().await?;
    let restarted = connect_isolated(control, install).await?;
    let tree = restarted.attach_tree().await?;
    anyhow::ensure!(restarted.session_list().await?.sessions.is_empty());
    let restored = tree.workspaces[0]
        .layout
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing layout"))?;
    anyhow::ensure!(restored.panes["p"].server_session.is_none());
    let resumed = restarted
        .resume_download(&download.download_id, &decode_file_bytes(&prefix.data)?)
        .await?;
    anyhow::ensure!(resumed.bytes == b"original");
    restarted
        .resume_upload(&upload.upload_id, b"abcdef")
        .await?;
    let bytes = restarted.download_bytes(workspace, "partial").await?;
    anyhow::ensure!(decode_file_bytes(&bytes.data)? == b"abcdef");
    eprintln!("daemon TTL, layout-only restart and upload/download recovery passed");
    restarted.close().await;
    Ok(())
}

async fn check_remote_files(
    client: &Client,
    transport: &cob_server_bootstrap::SshServerTransport<'_>,
    root: &str,
    ws: &str,
) -> anyhow::Result<()> {
    let file = client
        .upload_bytes(ws, "file", b"original", None, false)
        .await?;
    let stale = client
        .upload_bytes(ws, "file", b"new", Some("outdated"), false)
        .await;
    anyhow::ensure!(
        matches!(stale, Err(ClientError::Protocol(e)) if e.code == ErrorCode::Conflict && e.file_revision.as_ref().is_some_and(|r| r.current_etag == file.etag))
    );
    anyhow::ensure!(
        transport
            .exec(&format!("chmod 000 {root}/two/file"))
            .await?
            .success
    );
    let denied = client.download_bytes(ws, "file").await;
    anyhow::ensure!(
        transport
            .exec(&format!("chmod 600 {root}/two/file"))
            .await?
            .success
    );
    anyhow::ensure!(
        matches!(denied, Err(ClientError::Protocol(e)) if e.code == ErrorCode::PermissionDenied)
    );
    let delete = json!({"workspace_id":ws, "path":"file", "trash":true});
    let failed = client.request(METHOD_FILES_DELETE, delete.clone()).await;
    anyhow::ensure!(
        matches!(&failed, Err(ClientError::Protocol(e)) if e.code == ErrorCode::Unsupported),
        "trash unavailable: {failed:?}"
    );
    let bytes = client.download_bytes(ws, "file").await?;
    anyhow::ensure!(decode_file_bytes(&bytes.data)? == b"original");
    anyhow::ensure!(
        transport
            .exec(&format!("unlink {root}/data/Trash"))
            .await?
            .success
    );
    let deleted = client.request(METHOD_FILES_DELETE, delete).await?;
    anyhow::ensure!(deleted["recycled"] == true);
    let restore = json!({"workspace_id":ws, "path":"file"});
    client
        .upload_bytes(ws, "file", b"replacement", None, false)
        .await?;
    let collision = client
        .request(METHOD_FILES_RESTORE_TRASH, restore.clone())
        .await;
    anyhow::ensure!(
        matches!(collision, Err(ClientError::Protocol(e)) if e.code == ErrorCode::AlreadyExists)
    );
    client
        .request(
            METHOD_FILES_DELETE,
            json!({"workspace_id":ws, "path":"file","trash":false}),
        )
        .await?;
    client.request(METHOD_FILES_RESTORE_TRASH, restore).await?;
    let bytes = client.download_bytes(ws, "file").await?;
    anyhow::ensure!(decode_file_bytes(&bytes.data)? == b"original");
    eprintln!("file permissions, stale write, unavailable trash, collision and restore passed");
    Ok(())
}
