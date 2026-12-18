//! End-to-end attachment to a real `cobdeck-server --stdio` process through
//! the in-process SSH server's exec channel bridge.

use cob_server_bootstrap::{ServerInstall, ServerTarget, open_stdio_stream};
use cob_server_client::{Client, ClientIdentity};
use cob_server_protocol::{
    CAPABILITY_ECHO, CAPABILITY_EVENTS, CAPABILITY_FILES, CAPABILITY_GIT, CAPABILITY_SEARCH,
    CAPABILITY_WORKSPACE, METHOD_FILES_LIST, METHOD_WORKSPACE_OPEN, OpenWorkspaceParams,
    PROTOCOL_VERSION, PlatformInfo, ServerInfo, WorkspaceInfo,
};
use cob_ssh::test_support::TestSshServer;
use serde_json::json;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn attaches_remote_server_over_ssh_exec_stream() {
    let workspace = tempfile::tempdir().unwrap();
    let state_dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(workspace.path())
        .unwrap()
        .display()
        .to_string();

    let ssh = TestSshServer::start().await.unwrap();
    ssh.set_exec_program(
        env!("CARGO_BIN_EXE_cobdeck-server"),
        vec![
            "--stdio".to_string(),
            "--state-dir".to_string(),
            state_dir.path().display().to_string(),
        ],
    );
    let session = ssh.connect().await.unwrap();
    let control = session.control.clone();

    let install = ServerInstall {
        target: ServerTarget::LinuxX86_64,
        state_root: "/remote/.cobdeck".to_string(),
        binary_path: "/remote/.cobdeck/cobdeck-server-v0.0.0".to_string(),
        sha256: String::new(),
        uploaded: false,
        info: ServerInfo {
            server_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_VERSION,
            platform: PlatformInfo {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
            },
            capabilities: Vec::new(),
        },
    };
    let stream = open_stdio_stream(&control, &install).await.unwrap();
    let (client, welcome) = Client::connect(stream, ClientIdentity::default())
        .await
        .unwrap();

    assert_eq!(welcome.protocol_version, PROTOCOL_VERSION);
    for capability in [
        CAPABILITY_WORKSPACE,
        CAPABILITY_FILES,
        CAPABILITY_GIT,
        CAPABILITY_SEARCH,
        CAPABILITY_EVENTS,
        CAPABILITY_ECHO,
    ] {
        assert!(
            welcome.capabilities.iter().any(|item| item == capability),
            "welcome is missing capability {capability}"
        );
    }
    assert_eq!(client.health().await.unwrap().status, "ok");

    let opened: WorkspaceInfo = client
        .request_typed(
            METHOD_WORKSPACE_OPEN,
            &OpenWorkspaceParams { root: root.clone() },
        )
        .await
        .unwrap();
    assert_eq!(opened.root, root);
    assert!(!opened.id.is_empty());

    let listing = client
        .request(
            METHOD_FILES_LIST,
            json!({ "workspace_id": opened.id, "path": "" }),
        )
        .await
        .unwrap();
    assert!(listing["entries"].is_array());

    client.close().await;
    drop(session);
}

#[tokio::test]
async fn raw_exec_stream_carries_bytes_and_closes_on_eof() {
    let ssh = TestSshServer::start().await.unwrap();
    let session = ssh.connect().await.unwrap();
    let mut stream = session
        .control
        .open_exec_stream("stream-echo", Duration::from_secs(5))
        .await
        .unwrap();

    stream.write_all(b"hello\0world\n").await.unwrap();
    stream.flush().await.unwrap();
    let mut received = [0u8; 12];
    stream.read_exact(&mut received).await.unwrap();
    assert_eq!(&received, b"hello\0world\n");

    stream.shutdown().await.unwrap();
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut rest))
        .await
        .unwrap()
        .unwrap();
    assert!(rest.is_empty());
    drop(session);
}
