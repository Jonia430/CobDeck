use super::*;
use cob_server_protocol::{
    AgentChangedEnvelope, AgentDiscoveryEntry, AgentDiscoveryResult, AgentHealthDto,
    AgentIdentity, AgentListResult, AgentRespondResult, AgentSnapshot, AgentStatusDto,
    HostDirEntry, HostDirResult, HostInfoResult, HostListDirsResult, METHOD_AGENT_DISCOVER,
    METHOD_AGENT_LIST, METHOD_AGENT_RESPOND, METHOD_AGENT_SEEN, METHOD_AGENT_SNAPSHOT,
    METHOD_HOST_CANONICAL_DIR, METHOD_HOST_INFO, METHOD_HOST_LIST_DIRS, METHOD_SESSION_ACK,
    METHOD_SESSION_ATTACH, METHOD_SESSION_CLOSE, METHOD_SESSION_CREATE, METHOD_SESSION_DETACH,
    METHOD_SESSION_INPUT, METHOD_SESSION_LIST, METHOD_SESSION_RESIZE,
    METHOD_SESSION_SET_PALETTE, METHOD_TERMINAL_SNAPSHOT, OperationResult, PendingInteraction,
    ProgramStateDto, ProgramStatusRecord, SessionAckParams, SessionAttachMode,
    SessionAttachParams, SessionAttachResult, SessionCreateParams, SessionCreateResult,
    SessionDetachParams, SessionEventDto, SessionEventEnvelope, SessionInfo, SessionInput,
    SessionInputParams, SessionListResult, SessionResizeParams, SessionSetPaletteParams,
    TOPIC_AGENT_CHANGED, TOPIC_FILES_CHANGED, TOPIC_SESSION_EVENT, TOPIC_TERMINAL_DELTA,
    TOPIC_TERMINAL_SNAPSHOT, TerminalDeltaEnvelope, TerminalFrame, TerminalFrameDelta,
    TerminalPalette, TerminalSnapshotEnvelope, TerminalSnapshotParams, TerminalSnapshotResult,
};
use cob_term_core::{CellData, Frame, FrameData, FrameDelta, Palette};
use serde_json::json;
use tokio::io::{AsyncWriteExt, DuplexStream, duplex};

const DOWNLOAD_ID: &str = "download-1";

struct ScriptServer {
    reader: BufReader<tokio::io::ReadHalf<DuplexStream>>,
    writer: tokio::io::WriteHalf<DuplexStream>,
}

impl ScriptServer {
    async fn read_client_message(&mut self) -> ClientMessage {
        let frame = read_frame_async(&mut self.reader)
            .await
            .expect("read frame")
            .expect("stream closed");
        decode(&frame).expect("decode client message")
    }

    async fn send_server_message(&mut self, message: &ServerMessage) {
        let mut bytes = encode(message).unwrap();
        bytes.push(b'\n');
        self.writer.write_all(&bytes).await.unwrap();
        self.writer.flush().await.unwrap();
    }

    async fn handshake(&mut self) {
        let hello = self.read_client_message().await;
        assert!(matches!(hello, ClientMessage::Hello { .. }));
        let welcome = ServerMessage::Welcome {
            protocol_version: PROTOCOL_VERSION,
            server_version: "0.2.4".into(),
            platform: cob_server_protocol::PlatformInfo {
                os: "linux".into(),
                arch: "x86_64".into(),
            },
            capabilities: Vec::new(),
            heartbeat_interval_ms: 50,
        };
        self.send_server_message(&welcome).await;
    }

    async fn expect_request(&mut self, method: &str) -> (u64, Value) {
        match self.read_client_message().await {
            ClientMessage::Request {
                id,
                method: actual,
                params,
            } => {
                assert_eq!(actual, method);
                (id, params)
            }
            other => panic!("expected {method} request, got {other:?}"),
        }
    }

    async fn reply_ok<T: Serialize>(&mut self, id: u64, result: &T) {
        let value = serde_json::to_value(result).unwrap();
        self.send_server_message(&ServerMessage::response_ok(id, value))
            .await;
    }

    async fn reply_error(&mut self, id: u64, error: ProtocolError) {
        self.send_server_message(&ServerMessage::response_err(id, error))
            .await;
    }

    async fn send_event(&mut self, topic: &str, seq: u64, payload: Value) {
        self.send_server_message(&ServerMessage::Event {
            topic: topic.to_string(),
            seq,
            payload,
        })
        .await;
    }

    async fn send_session_delta(&mut self, event_seq: u64, envelope: &TerminalDeltaEnvelope) {
        self.send_event(
            TOPIC_TERMINAL_DELTA,
            event_seq,
            serde_json::to_value(envelope).unwrap(),
        )
        .await;
    }

    async fn send_session_snapshot(
        &mut self,
        event_seq: u64,
        envelope: &TerminalSnapshotEnvelope,
    ) {
        self.send_event(
            TOPIC_TERMINAL_SNAPSHOT,
            event_seq,
            serde_json::to_value(envelope).unwrap(),
        )
        .await;
    }

    async fn send_session_event(&mut self, event_seq: u64, envelope: &SessionEventEnvelope) {
        self.send_event(
            TOPIC_SESSION_EVENT,
            event_seq,
            serde_json::to_value(envelope).unwrap(),
        )
        .await;
    }

    async fn send_agent_changed(&mut self, event_seq: u64, envelope: &AgentChangedEnvelope) {
        self.send_event(
            TOPIC_AGENT_CHANGED,
            event_seq,
            serde_json::to_value(envelope).unwrap(),
        )
        .await;
    }

    async fn drain_until_goodbye(&mut self) -> Vec<String> {
        let mut methods = Vec::new();
        loop {
            let frame = match read_frame_async(&mut self.reader).await {
                Ok(Some(frame)) => frame,
                _ => break,
            };
            match decode::<ClientMessage>(&frame).unwrap() {
                ClientMessage::Request { id, method, .. } => {
                    methods.push(method);
                    self.reply_error(
                        id,
                        ProtocolError::new(ErrorCode::InvalidParams, "unexpected request"),
                    )
                    .await;
                }
                ClientMessage::Goodbye => break,
                _ => {}
            }
        }
        methods
    }
}

async fn scripted_client<F, Fut>(script: F) -> (Client, JoinHandle<()>)
where
    F: FnOnce(ScriptServer) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send,
{
    let (client_side, server_side) = duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (read_half, write_half) = tokio::io::split(server_side);
        let mut server = ScriptServer {
            reader: BufReader::new(read_half),
            writer: write_half,
        };
        server.handshake().await;
        script(server).await;
    });
    let (client, _) = Client::connect(client_side, ClientIdentity::default())
        .await
        .unwrap();
    (client, server)
}

#[tokio::test]
async fn cancelling_one_search_sends_its_id_and_keeps_the_stream_usable() {
    let (sent, received) = oneshot::channel();
    let (client, server) = scripted_client(move |mut server| async move {
        let (id, _) = server.expect_request("files.search").await;
        sent.send(()).unwrap();
        assert!(matches!(server.read_client_message().await,
            ClientMessage::Cancel { id: cancelled } if cancelled == id));
        server.reply_ok(id, &"late").await;
        let (next, _) = server.expect_request("files.find").await;
        server.reply_ok(next, &"current").await;
    })
    .await;
    let result = client
        .request_cancellable("files.search", Value::Null, Duration::from_secs(2), async {
            received.await.unwrap()
        })
        .await
        .unwrap();
    assert!(result.is_none());
    assert!(client.shared.pending.lock().await.is_empty());
    assert_eq!(
        client.request("files.find", Value::Null).await.unwrap(),
        "current"
    );
    server.await.unwrap();
}

fn download_status_result(
    size: u64,
    chunk_size: u32,
    transferred: u64,
) -> DownloadStatusResult {
    DownloadStatusResult {
        download_id: DOWNLOAD_ID.into(),
        workspace_id: "workspace-1".into(),
        path: "file.bin".into(),
        transferred,
        size,
        chunk_size,
    }
}

fn download_chunk_result(offset: u64, bytes: &[u8], eof: bool) -> FileChunk {
    FileChunk {
        download_id: DOWNLOAD_ID.into(),
        offset,
        data: encode_file_bytes(bytes),
        eof,
    }
}

async fn expect_download_status(server: &mut ScriptServer, status: DownloadStatusResult) {
    let (id, params) = server.expect_request(METHOD_FILES_DOWNLOAD_STATUS).await;
    let params: DownloadStatusParams = serde_json::from_value(params).unwrap();
    assert_eq!(params.download_id, DOWNLOAD_ID);
    server.reply_ok(id, &status).await;
}

async fn expect_download_chunk(server: &mut ScriptServer, offset: u64, length: u32) -> u64 {
    let (id, params) = server.expect_request(METHOD_FILES_DOWNLOAD_CHUNK).await;
    let params: DownloadChunkParams = serde_json::from_value(params).unwrap();
    assert_eq!(params.download_id, DOWNLOAD_ID);
    assert_eq!(params.offset, offset);
    assert_eq!(params.length, length);
    id
}

async fn expect_download_finish(server: &mut ScriptServer) {
    let (id, params) = server.expect_request(METHOD_FILES_DOWNLOAD_FINISH).await;
    let params: DownloadFinishParams = serde_json::from_value(params).unwrap();
    assert_eq!(params.download_id, DOWNLOAD_ID);
    server.reply_ok(id, &OperationResult::ok()).await;
}

#[test]
fn child_io_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<ChildIo>();
}

#[tokio::test]
async fn resume_download_appends_missing_chunks_from_partial() {
    let payload = b"abcdefghijklmnopqrstuvwxyz";
    let (client, server) = scripted_client(move |mut server| async move {
        expect_download_status(
            &mut server,
            download_status_result(payload.len() as u64, 10, 0),
        )
        .await;
        let id = expect_download_chunk(&mut server, 7, 10).await;
        let chunk = download_chunk_result(7, &payload[7..17], false);
        server.reply_ok(id, &chunk).await;
        let id = expect_download_chunk(&mut server, 17, 9).await;
        let chunk = download_chunk_result(17, &payload[17..26], true);
        server.reply_ok(id, &chunk).await;
        expect_download_finish(&mut server).await;
    })
    .await;

    let resumed = client
        .resume_download(DOWNLOAD_ID, &payload[..7])
        .await
        .unwrap();
    assert_eq!(resumed.workspace_id, "workspace-1");
    assert_eq!(resumed.path, "file.bin");
    assert_eq!(resumed.size, payload.len() as u64);
    assert_eq!(resumed.bytes, payload.as_slice());
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn resume_download_with_empty_partial_downloads_full_file() {
    let payload = b"abcde";
    let (client, server) = scripted_client(move |mut server| async move {
        expect_download_status(&mut server, download_status_result(5, 4, 0)).await;
        let id = expect_download_chunk(&mut server, 0, 4).await;
        let chunk = download_chunk_result(0, &payload[..4], false);
        server.reply_ok(id, &chunk).await;
        let id = expect_download_chunk(&mut server, 4, 1).await;
        let chunk = download_chunk_result(4, &payload[4..], true);
        server.reply_ok(id, &chunk).await;
        expect_download_finish(&mut server).await;
    })
    .await;

    let resumed = client.resume_download(DOWNLOAD_ID, b"").await.unwrap();
    assert_eq!(resumed.size, 5);
    assert_eq!(resumed.bytes, payload.as_slice());
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn resume_download_finishes_zero_byte_file_without_chunks() {
    let (client, server) = scripted_client(|mut server| async move {
        expect_download_status(&mut server, download_status_result(0, 8, 0)).await;
        expect_download_finish(&mut server).await;
    })
    .await;

    let resumed = client.resume_download(DOWNLOAD_ID, b"").await.unwrap();
    assert_eq!(resumed.workspace_id, "workspace-1");
    assert_eq!(resumed.path, "file.bin");
    assert_eq!(resumed.size, 0);
    assert!(resumed.bytes.is_empty());
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn resume_download_rejects_partial_larger_than_size() {
    let (client, server) = scripted_client(|mut server| async move {
        expect_download_status(&mut server, download_status_result(3, 8, 0)).await;
        let methods = server.drain_until_goodbye().await;
        assert!(methods.is_empty(), "unexpected requests: {methods:?}");
    })
    .await;

    let error = client
        .resume_download(DOWNLOAD_ID, b"abcd")
        .await
        .unwrap_err();
    match error {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::InvalidParams);
            assert!(error.message.contains("partial"), "{}", error.message);
            assert!(error.message.contains('3'), "{}", error.message);
        }
        other => panic!("expected invalid_params, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn resume_download_keeps_session_open_after_chunk_error() {
    let payload = b"0123456789";
    let (client, server) = scripted_client(move |mut server| async move {
        expect_download_status(&mut server, download_status_result(10, 4, 0)).await;
        let id = expect_download_chunk(&mut server, 3, 4).await;
        server
            .reply_error(
                id,
                ProtocolError::new(ErrorCode::Internal, "transient chunk failure"),
            )
            .await;

        expect_download_status(&mut server, download_status_result(10, 4, 0)).await;
        let id = expect_download_chunk(&mut server, 3, 4).await;
        let chunk = download_chunk_result(3, &payload[3..7], false);
        server.reply_ok(id, &chunk).await;
        let id = expect_download_chunk(&mut server, 7, 3).await;
        let chunk = download_chunk_result(7, &payload[7..10], true);
        server.reply_ok(id, &chunk).await;
        expect_download_finish(&mut server).await;
    })
    .await;

    let partial = &payload[..3];
    let first = client.resume_download(DOWNLOAD_ID, partial).await;
    match first {
        Err(ClientError::Protocol(error)) => {
            assert_eq!(error.code, ErrorCode::Internal);
            assert_eq!(error.message, "transient chunk failure");
        }
        other => panic!("expected chunk error, got {other:?}"),
    }
    let resumed = client.resume_download(DOWNLOAD_ID, partial).await.unwrap();
    assert_eq!(resumed.size, 10);
    assert_eq!(resumed.bytes, payload.as_slice());
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn resume_download_rejects_non_advancing_empty_chunk() {
    let (client, server) = scripted_client(|mut server| async move {
        expect_download_status(&mut server, download_status_result(5, 4, 0)).await;
        let id = expect_download_chunk(&mut server, 0, 4).await;
        let chunk = download_chunk_result(0, b"", false);
        server.reply_ok(id, &chunk).await;
        let methods = server.drain_until_goodbye().await;
        assert!(methods.is_empty(), "unexpected requests: {methods:?}");
    })
    .await;

    let error = client.resume_download(DOWNLOAD_ID, b"").await.unwrap_err();
    match error {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::Internal);
            assert!(error.message.contains("empty"), "{}", error.message);
        }
        other => panic!("expected empty-chunk error, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn resume_download_maps_invalid_base64_to_protocol_error() {
    let (client, server) = scripted_client(|mut server| async move {
        expect_download_status(&mut server, download_status_result(4, 4, 0)).await;
        let id = expect_download_chunk(&mut server, 0, 4).await;
        let chunk = FileChunk {
            download_id: DOWNLOAD_ID.into(),
            offset: 0,
            data: "!!!not-base64!!!".into(),
            eof: false,
        };
        server.reply_ok(id, &chunk).await;
        let methods = server.drain_until_goodbye().await;
        assert!(methods.is_empty(), "unexpected requests: {methods:?}");
    })
    .await;

    let error = client.resume_download(DOWNLOAD_ID, b"").await.unwrap_err();
    match error {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::InvalidParams);
            assert!(
                error.message.contains("invalid base64"),
                "{}",
                error.message
            );
        }
        other => panic!("expected invalid base64 protocol error, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn resume_download_rejects_mismatched_chunk_offset() {
    let (client, server) = scripted_client(|mut server| async move {
        expect_download_status(&mut server, download_status_result(5, 4, 0)).await;
        let id = expect_download_chunk(&mut server, 0, 4).await;
        let chunk = download_chunk_result(2, b"abcd", false);
        server.reply_ok(id, &chunk).await;
        let methods = server.drain_until_goodbye().await;
        assert!(methods.is_empty(), "unexpected requests: {methods:?}");
    })
    .await;

    let error = client.resume_download(DOWNLOAD_ID, b"").await.unwrap_err();
    match error {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::Internal);
            assert!(error.message.contains("offset"), "{}", error.message);
        }
        other => panic!("expected offset mismatch error, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn resume_download_with_progress_reports_each_advancing_chunk() {
    let payload = b"abcdefghijklmnopqrstuvwxyz";
    let (client, server) = scripted_client(move |mut server| async move {
        expect_download_status(
            &mut server,
            download_status_result(payload.len() as u64, 10, 0),
        )
        .await;
        let id = expect_download_chunk(&mut server, 7, 10).await;
        let chunk = download_chunk_result(7, &payload[7..17], false);
        server.reply_ok(id, &chunk).await;
        let id = expect_download_chunk(&mut server, 17, 9).await;
        let chunk = download_chunk_result(17, &payload[17..26], true);
        server.reply_ok(id, &chunk).await;
        expect_download_finish(&mut server).await;
    })
    .await;

    let mut progress = Vec::new();
    let resumed = client
        .resume_download_with_progress(DOWNLOAD_ID, &payload[..7], |done, total| {
            progress.push((done, total))
        })
        .await
        .unwrap();
    assert_eq!(resumed.bytes, payload.as_slice());
    assert_eq!(progress, vec![(17, 26), (26, 26)]);
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn resume_download_with_progress_empty_partial_reports_from_first_chunk() {
    let payload = b"abcde";
    let (client, server) = scripted_client(move |mut server| async move {
        expect_download_status(&mut server, download_status_result(5, 4, 0)).await;
        let id = expect_download_chunk(&mut server, 0, 4).await;
        let chunk = download_chunk_result(0, &payload[..4], false);
        server.reply_ok(id, &chunk).await;
        let id = expect_download_chunk(&mut server, 4, 1).await;
        let chunk = download_chunk_result(4, &payload[4..], true);
        server.reply_ok(id, &chunk).await;
        expect_download_finish(&mut server).await;
    })
    .await;

    let mut progress = Vec::new();
    let resumed = client
        .resume_download_with_progress(DOWNLOAD_ID, b"", |done, total| {
            progress.push((done, total))
        })
        .await
        .unwrap();
    assert_eq!(resumed.bytes, payload.as_slice());
    assert_eq!(progress, vec![(4, 5), (5, 5)]);
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn resume_download_with_progress_retries_after_error_keeping_session_open() {
    let payload = b"0123456789";
    let (client, server) = scripted_client(move |mut server| async move {
        expect_download_status(&mut server, download_status_result(10, 4, 0)).await;
        let id = expect_download_chunk(&mut server, 3, 4).await;
        server
            .reply_error(
                id,
                ProtocolError::new(ErrorCode::Internal, "transient chunk failure"),
            )
            .await;

        expect_download_status(&mut server, download_status_result(10, 4, 0)).await;
        let id = expect_download_chunk(&mut server, 3, 4).await;
        let chunk = download_chunk_result(3, &payload[3..7], false);
        server.reply_ok(id, &chunk).await;
        let id = expect_download_chunk(&mut server, 7, 3).await;
        let chunk = download_chunk_result(7, &payload[7..10], true);
        server.reply_ok(id, &chunk).await;
        expect_download_finish(&mut server).await;
    })
    .await;

    let partial = &payload[..3];
    let mut first_progress = Vec::new();
    let first = client
        .resume_download_with_progress(DOWNLOAD_ID, partial, |done, total| {
            first_progress.push((done, total))
        })
        .await;
    match first {
        Err(ClientError::Protocol(error)) => {
            assert_eq!(error.code, ErrorCode::Internal);
            assert_eq!(error.message, "transient chunk failure");
        }
        other => panic!("expected chunk error, got {other:?}"),
    }
    assert!(first_progress.is_empty());

    let mut progress = Vec::new();
    let resumed = client
        .resume_download_with_progress(DOWNLOAD_ID, partial, |done, total| {
            progress.push((done, total))
        })
        .await
        .unwrap();
    assert_eq!(resumed.bytes, payload.as_slice());
    assert_eq!(progress, vec![(7, 10), (10, 10)]);
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn resume_download_with_progress_rejects_validation_errors_without_progress() {
    let (client, server) = scripted_client(|mut server| async move {
        expect_download_status(&mut server, download_status_result(3, 8, 0)).await;

        expect_download_status(&mut server, download_status_result(4, 4, 0)).await;
        let id = expect_download_chunk(&mut server, 0, 4).await;
        let chunk = download_chunk_result(0, b"abcde", false);
        server.reply_ok(id, &chunk).await;

        expect_download_status(&mut server, download_status_result(10, 4, 0)).await;
        let id = expect_download_chunk(&mut server, 0, 4).await;
        let chunk = download_chunk_result(0, b"abcd", true);
        server.reply_ok(id, &chunk).await;

        let methods = server.drain_until_goodbye().await;
        assert!(methods.is_empty(), "unexpected requests: {methods:?}");
    })
    .await;

    let mut progress = Vec::new();
    let oversized = client
        .resume_download_with_progress(DOWNLOAD_ID, b"abcd", |done, total| {
            progress.push((done, total))
        })
        .await
        .unwrap_err();
    match oversized {
        ClientError::Protocol(error) => assert_eq!(error.code, ErrorCode::InvalidParams),
        other => panic!("expected invalid_params, got {other:?}"),
    }

    let overrun = client
        .resume_download_with_progress(DOWNLOAD_ID, b"", |done, total| {
            progress.push((done, total))
        })
        .await
        .unwrap_err();
    match overrun {
        ClientError::Protocol(error) => {
            assert!(
                error.message.contains("more download bytes"),
                "{}",
                error.message
            );
        }
        other => panic!("expected overrun error, got {other:?}"),
    }

    let early_eof = client
        .resume_download_with_progress(DOWNLOAD_ID, b"", |done, total| {
            progress.push((done, total))
        })
        .await
        .unwrap_err();
    match early_eof {
        ClientError::Protocol(error) => {
            assert!(error.message.contains("ended before"), "{}", error.message);
        }
        other => panic!("expected early eof error, got {other:?}"),
    }
    assert!(progress.is_empty(), "unexpected progress: {progress:?}");
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn large_git_patch_round_trips_across_frames() {
    let (client, server) = scripted_client(|mut server| async move {
        let (id, _) = server.expect_request("git.show").await;
        let mut wire = Vec::new();
        let patch = "+\u{6587}\n".repeat(MAX_FRAME_BYTES / 5 + 1);
        cob_server_protocol::write_git_result(&mut wire, id, json!({"patch":patch})).unwrap();
        server.writer.write_all(&wire).await.unwrap();
    })
    .await;
    let result = client.request("git.show", json!({})).await.unwrap();
    assert_eq!(result["patch"], "+\u{6587}\n".repeat(MAX_FRAME_BYTES / 5 + 1));
    server.await.unwrap();
}

#[tokio::test]
async fn handshake_against_scripted_stream() {
    // Server side: read hello, answer welcome, answer one request, close.
    let (client_side, server_side) = duplex(64 * 1024);
    let server = tokio::spawn(async move {
        let (read_half, mut write_half) = tokio::io::split(server_side);
        let mut reader = BufReader::new(read_half);
        let frame = read_frame_async(&mut reader).await.unwrap().unwrap();
        let hello: ClientMessage = decode(&frame).unwrap();
        assert!(matches!(hello, ClientMessage::Hello { .. }));
        let welcome = ServerMessage::Welcome {
            protocol_version: PROTOCOL_VERSION,
            server_version: "0.2.4".into(),
            platform: cob_server_protocol::PlatformInfo {
                os: "linux".into(),
                arch: "x86_64".into(),
            },
            capabilities: vec!["health".into(), "echo".into()],
            heartbeat_interval_ms: 50,
        };
        let mut bytes = encode(&welcome).unwrap();
        bytes.push(b'\n');
        write_half.write_all(&bytes).await.unwrap();
        write_half.flush().await.unwrap();

        loop {
            let frame = match read_frame_async(&mut reader).await {
                Ok(Some(frame)) => frame,
                _ => break,
            };
            match decode::<ClientMessage>(&frame).unwrap() {
                ClientMessage::Request { id, method, params } => {
                    let result = match method.as_str() {
                        "echo" => echo_payload(&params)
                            .map(|payload| serde_json::json!({"payload": payload})),
                        "health" => Ok(serde_json::json!({
                            "status":"ok",
                            "server_version":"0.2.4",
                            "protocol_version":PROTOCOL_VERSION,
                            "platform":{"os":"linux","arch":"x86_64"},
                            "uptime_ms":1
                        })),
                        _ => Err(ProtocolError::new(
                            ErrorCode::UnknownMethod,
                            "unknown method",
                        )),
                    };
                    let reply = match result {
                        Ok(value) => ServerMessage::response_ok(id, value),
                        Err(error) => ServerMessage::response_err(id, error),
                    };
                    let mut bytes = encode(&reply).unwrap();
                    bytes.push(b'\n');
                    write_half.write_all(&bytes).await.unwrap();
                    write_half.flush().await.unwrap();
                }
                ClientMessage::Ping { id } => {
                    let mut bytes = encode(&ServerMessage::Pong { id }).unwrap();
                    bytes.push(b'\n');
                    write_half.write_all(&bytes).await.unwrap();
                    write_half.flush().await.unwrap();
                }
                ClientMessage::Goodbye => break,
                _ => {}
            }
        }
    });

    let (client, welcome) = Client::connect(client_side, ClientIdentity::default())
        .await
        .unwrap();
    assert_eq!(welcome.server_version, "0.2.4");
    assert_eq!(welcome.capabilities, vec!["health", "echo"]);
    let health = client.health().await.unwrap();
    assert_eq!(health.status, "ok");
    let echoed = client.echo(serde_json::json!({"k": [1, 2]})).await.unwrap();
    assert_eq!(echoed, serde_json::json!({"k": [1, 2]}));
    client.ping(Duration::from_secs(1)).await.unwrap();
    let unknown = client.request("nope", serde_json::json!({})).await;
    match unknown {
        Err(ClientError::Protocol(error)) => assert_eq!(error.code, ErrorCode::UnknownMethod),
        other => panic!("expected unknown_method, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}

fn session_info(session_id: &str) -> SessionInfo {
    SessionInfo {
        session_id: session_id.to_string(),
        label: "bash".to_string(),
        title: "bash".to_string(),
        cwd: Some("/srv".to_string()),
        shell_pid: Some(4242),
        cols: 4,
        rows: 2,
        running: true,
        exit_code: None,
        created_at: 1_700_000_000,
        attached: true,
        last_active_at: 1_700_000_100,
        detached_since: None,
    }
}

fn session_frame_data(generation: u64) -> FrameData {
    FrameData {
        cols: 4,
        rows: 2,
        cells: vec![CellData::default(); 8],
        wrapped_rows: vec![false; 2],
        cursor: Default::default(),
        display_offset: 0,
        history_size: 0,
        modes: Default::default(),
        generation,
        hyperlinks: Vec::new(),
        row_timestamps: Vec::new(),
    }
}

fn session_frame(cells: &[(usize, char)], generation: u64) -> Frame {
    let mut data = session_frame_data(generation);
    for (index, ch) in cells {
        data.cells[*index].ch = *ch;
    }
    data.into_frame()
}

fn sized_session_frame(
    cols: u16,
    rows: u16,
    cells: &[(usize, char)],
    generation: u64,
) -> Frame {
    let mut data = FrameData {
        cols,
        rows,
        cells: vec![CellData::default(); usize::from(cols) * usize::from(rows)],
        wrapped_rows: vec![false; usize::from(rows)],
        cursor: Default::default(),
        display_offset: 0,
        history_size: 0,
        modes: Default::default(),
        generation,
        hyperlinks: Vec::new(),
        row_timestamps: Vec::new(),
    };
    for (index, ch) in cells {
        data.cells[*index].ch = *ch;
    }
    data.into_frame()
}

fn frame_data(frame: &Frame) -> FrameData {
    FrameData::from_frame(frame)
}

fn delta_between(before: &Frame, after: &Frame) -> TerminalFrameDelta {
    TerminalFrameDelta::from(FrameDelta::diff(before, after).expect("same dimensions"))
}

fn snapshot_attach_result(
    session_id: &str,
    frame: Frame,
    seq: u64,
    generation: u64,
) -> SessionAttachResult {
    SessionAttachResult {
        session: session_info(session_id),
        mode: SessionAttachMode::Snapshot,
        snapshot: Some(TerminalFrame::from(frame)),
        seq,
        generation,
        deltas: Vec::new(),
    }
}

fn expect_internal(error: ClientError, needle: &str) {
    match error {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::Internal, "{error:?}");
            assert!(error.message.contains(needle), "{}", error.message);
        }
        other => panic!("expected internal protocol error, got {other:?}"),
    }
}

#[tokio::test]
async fn session_rpcs_send_typed_params_and_decode_results() {
    let info = session_info("s-1");
    let server_info = info.clone();
    let palette = TerminalPalette::from(Palette::default());
    let server_palette = palette.clone();
    let (client, server) = scripted_client(move |mut server| {
        let info = server_info.clone();
        let palette = server_palette.clone();
        async move {
            let (id, params) = server.expect_request(METHOD_SESSION_CREATE).await;
            let params: SessionCreateParams = serde_json::from_value(params).unwrap();
            assert_eq!(params.cwd.as_deref(), Some("/srv"));
            assert_eq!(params.label.as_deref(), Some("build"));
            assert_eq!((params.cols, params.rows), (100, 30));
            assert_eq!(params.scrollback, Some(5000));
            server
                .reply_ok(
                    id,
                    &SessionCreateResult {
                        session: info.clone(),
                    },
                )
                .await;

            let (id, params) = server.expect_request(METHOD_SESSION_LIST).await;
            assert_eq!(params, json!({}));
            server
                .reply_ok(
                    id,
                    &SessionListResult {
                        sessions: vec![info.clone()],
                    },
                )
                .await;

            let (id, params) = server.expect_request(METHOD_SESSION_INPUT).await;
            let params: SessionInputParams = serde_json::from_value(params).unwrap();
            assert_eq!(params.session_id, "s-1");
            assert_eq!(params.input, SessionInput::text("hi"));
            server.reply_ok(id, &OperationResult::ok()).await;

            let (id, params) = server.expect_request(METHOD_SESSION_RESIZE).await;
            let params: SessionResizeParams = serde_json::from_value(params).unwrap();
            assert_eq!(
                (params.session_id.as_str(), params.cols, params.rows),
                ("s-1", 120, 40)
            );
            server.reply_ok(id, &OperationResult::ok()).await;

            let (id, params) = server.expect_request(METHOD_SESSION_ACK).await;
            let params: SessionAckParams = serde_json::from_value(params).unwrap();
            assert_eq!((params.session_id.as_str(), params.seq), ("s-1", 17));
            server.reply_ok(id, &OperationResult::ok()).await;

            let (id, params) = server.expect_request(METHOD_SESSION_SET_PALETTE).await;
            let params: SessionSetPaletteParams = serde_json::from_value(params).unwrap();
            assert_eq!(params.session_id, "s-1");
            assert_eq!(params.palette, palette);
            server.reply_ok(id, &OperationResult::ok()).await;

            let (id, params) = server.expect_request(METHOD_TERMINAL_SNAPSHOT).await;
            let params: TerminalSnapshotParams = serde_json::from_value(params).unwrap();
            assert_eq!(params.session_id, "s-1");
            server
                .reply_ok(
                    id,
                    &TerminalSnapshotResult {
                        snapshot: TerminalFrame::from(session_frame(&[(0, 'S')], 7)),
                        seq: 9,
                        generation: 2,
                    },
                )
                .await;

            let (id, params) = server.expect_request(METHOD_SESSION_DETACH).await;
            let params: SessionDetachParams = serde_json::from_value(params).unwrap();
            assert_eq!(params.session_id, "s-1");
            server.reply_ok(id, &OperationResult::ok()).await;

            let (id, _) = server.expect_request(METHOD_SESSION_CLOSE).await;
            server
                .reply_error(
                    id,
                    ProtocolError::new(ErrorCode::NotFound, "no such session"),
                )
                .await;

            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let created = client
        .session_create(&SessionCreateParams {
            cwd: Some("/srv".into()),
            label: Some("build".into()),
            cols: 100,
            rows: 30,
            scrollback: Some(5000),
        })
        .await
        .unwrap();
    assert_eq!(created.session, info);
    let list = client.session_list().await.unwrap();
    assert_eq!(list.sessions, vec![info.clone()]);
    assert_eq!(
        client
            .session_input("s-1", SessionInput::text("hi"))
            .await
            .unwrap(),
        OperationResult::ok()
    );
    assert!(client.session_resize("s-1", 120, 40).await.unwrap().ok);
    assert!(client.session_ack("s-1", 17).await.unwrap().ok);
    assert!(client.session_set_palette("s-1", palette).await.unwrap().ok);
    let snapshot = client.terminal_snapshot("s-1").await.unwrap();
    assert_eq!(snapshot.seq, 9);
    assert_eq!(snapshot.generation, 2);
    assert_eq!(
        frame_data(&Frame::from(snapshot.snapshot)),
        frame_data(&session_frame(&[(0, 'S')], 7))
    );
    assert!(client.session_detach("s-1").await.unwrap().ok);
    match client.session_close("s-1").await.unwrap_err() {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::NotFound);
            assert_eq!(error.message, "no such session");
        }
        other => panic!("expected not_found, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn attach_session_snapshot_applies_typed_pushes_in_order() {
    let snapshot = session_frame(&[], 10);
    let after_one = session_frame(&[(0, 'A')], 11);
    let after_two = session_frame(&[(0, 'A'), (5, 'B')], 12);
    let first = delta_between(&snapshot, &after_one);
    let second = delta_between(&after_one, &after_two);
    let result = snapshot_attach_result("s-1", snapshot.clone(), 5, 3);
    let (client, server) = scripted_client(move |mut server| {
        let result = result.clone();
        let first = first.clone();
        let second = second.clone();
        async move {
            let (id, params) = server.expect_request(METHOD_SESSION_ATTACH).await;
            let params: SessionAttachParams = serde_json::from_value(params).unwrap();
            assert_eq!(params.session_id, "s-1");
            assert_eq!(params.last_acked_seq, None);
            assert_eq!(params.generation, None);
            server.reply_ok(id, &result).await;

            // Another session, another topic, an old generation and a
            // duplicate sequence are ignored; delta ordering uses the
            // envelope seq, not the event-log seq.
            server
                .send_session_delta(
                    90,
                    &TerminalDeltaEnvelope {
                        session_id: "other".into(),
                        generation: 3,
                        seq: 6,
                        delta: first.clone(),
                    },
                )
                .await;
            server
                .send_event(TOPIC_FILES_CHANGED, 91, json!({"workspace_id": "ws"}))
                .await;
            server
                .send_session_delta(
                    92,
                    &TerminalDeltaEnvelope {
                        session_id: "s-1".into(),
                        generation: 2,
                        seq: 6,
                        delta: first.clone(),
                    },
                )
                .await;
            server
                .send_session_delta(
                    93,
                    &TerminalDeltaEnvelope {
                        session_id: "s-1".into(),
                        generation: 3,
                        seq: 6,
                        delta: first.clone(),
                    },
                )
                .await;
            server
                .send_session_delta(
                    94,
                    &TerminalDeltaEnvelope {
                        session_id: "s-1".into(),
                        generation: 3,
                        seq: 6,
                        delta: first,
                    },
                )
                .await;
            server
                .send_session_event(
                    95,
                    &SessionEventEnvelope {
                        session_id: "other".into(),
                        event: SessionEventDto::Bell,
                    },
                )
                .await;
            server
                .send_session_event(
                    96,
                    &SessionEventEnvelope {
                        session_id: "s-1".into(),
                        event: SessionEventDto::Bell,
                    },
                )
                .await;
            server
                .send_session_delta(
                    97,
                    &TerminalDeltaEnvelope {
                        session_id: "s-1".into(),
                        generation: 3,
                        seq: 7,
                        delta: second,
                    },
                )
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut stream = client
        .attach_session(
            &SessionAttachParams {
                session_id: "s-1".into(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(stream.session_id(), "s-1");
    assert_eq!(stream.generation(), 3);
    assert_eq!(stream.seq(), 5);
    assert_eq!(frame_data(stream.frame()), frame_data(&snapshot));
    assert_eq!(
        stream.recv().await.unwrap(),
        SessionUpdate::Delta { seq: 6 }
    );
    assert_eq!(stream.seq(), 6);
    assert_eq!(frame_data(stream.frame()), frame_data(&after_one));
    assert_eq!(
        stream.recv().await.unwrap(),
        SessionUpdate::Event(SessionEventDto::Bell)
    );
    assert_eq!(
        stream.recv().await.unwrap(),
        SessionUpdate::Delta { seq: 7 }
    );
    assert_eq!(stream.seq(), 7);
    assert_eq!(frame_data(stream.frame()), frame_data(&after_two));
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn attach_session_resume_replays_deltas_and_accepts_next_push() {
    let base = session_frame(&[], 20);
    let replayed_one = session_frame(&[(1, 'R')], 21);
    let replayed_two = session_frame(&[(1, 'R'), (2, 'E')], 22);
    let pushed = session_frame(&[(1, 'R'), (2, 'E'), (3, 'S')], 23);
    let result = SessionAttachResult {
        session: session_info("s-1"),
        mode: SessionAttachMode::Resume,
        snapshot: None,
        seq: 8,
        generation: 4,
        deltas: vec![
            TerminalDeltaEnvelope {
                session_id: "s-1".into(),
                generation: 4,
                seq: 7,
                delta: delta_between(&base, &replayed_one),
            },
            TerminalDeltaEnvelope {
                session_id: "s-1".into(),
                generation: 4,
                seq: 8,
                delta: delta_between(&replayed_one, &replayed_two),
            },
        ],
    };
    let push = TerminalDeltaEnvelope {
        session_id: "s-1".into(),
        generation: 4,
        seq: 9,
        delta: delta_between(&replayed_two, &pushed),
    };
    let (client, server) = scripted_client(move |mut server| {
        let result = result.clone();
        let push = push.clone();
        async move {
            let (id, params) = server.expect_request(METHOD_SESSION_ATTACH).await;
            let params: SessionAttachParams = serde_json::from_value(params).unwrap();
            assert_eq!(params.session_id, "s-1");
            assert_eq!(params.last_acked_seq, Some(6));
            assert_eq!(params.generation, Some(4));
            server.reply_ok(id, &result).await;
            server.send_session_delta(12, &push).await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut stream = client
        .attach_session(
            &SessionAttachParams {
                session_id: "s-1".into(),
                last_acked_seq: Some(6),
                generation: Some(4),
            },
            Some(base),
        )
        .await
        .unwrap();
    assert_eq!(stream.generation(), 4);
    assert_eq!(stream.seq(), 8);
    assert_eq!(frame_data(stream.frame()), frame_data(&replayed_two));
    assert_eq!(
        stream.recv().await.unwrap(),
        SessionUpdate::Delta { seq: 9 }
    );
    assert_eq!(stream.seq(), 9);
    assert_eq!(frame_data(stream.frame()), frame_data(&pushed));
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn attach_session_rejects_inconsistent_attach_results() {
    let base = session_frame(&[], 30);
    let next = session_frame(&[(0, 'N')], 31);
    let delta = delta_between(&base, &next);
    let unexpected_delta = delta.clone();
    let (client, server) = scripted_client(move |mut server| {
        let delta = delta.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server
                .reply_ok(
                    id,
                    &SessionAttachResult {
                        session: session_info("s-1"),
                        mode: SessionAttachMode::Resume,
                        snapshot: None,
                        seq: 5,
                        generation: 4,
                        deltas: Vec::new(),
                    },
                )
                .await;

            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server
                .reply_ok(
                    id,
                    &SessionAttachResult {
                        session: session_info("s-1"),
                        mode: SessionAttachMode::Resume,
                        snapshot: None,
                        seq: 8,
                        generation: 4,
                        deltas: vec![TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 4,
                            seq: 6,
                            delta: delta.clone(),
                        }],
                    },
                )
                .await;

            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server
                .reply_ok(
                    id,
                    &SessionAttachResult {
                        session: session_info("s-1"),
                        mode: SessionAttachMode::Resume,
                        snapshot: None,
                        seq: 7,
                        generation: 4,
                        deltas: vec![TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 4,
                            seq: 7,
                            delta,
                        }],
                    },
                )
                .await;

            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server
                .reply_ok(
                    id,
                    &SessionAttachResult {
                        session: session_info("s-1"),
                        mode: SessionAttachMode::Snapshot,
                        snapshot: None,
                        seq: 1,
                        generation: 4,
                        deltas: Vec::new(),
                    },
                )
                .await;

            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server
                .reply_ok(
                    id,
                    &SessionAttachResult {
                        session: session_info("s-1"),
                        mode: SessionAttachMode::Snapshot,
                        snapshot: Some(TerminalFrame::from(session_frame(&[], 30))),
                        seq: 1,
                        generation: 4,
                        deltas: vec![TerminalDeltaEnvelope {
                            session_id: "s-1".into(),
                            generation: 4,
                            seq: 2,
                            delta: unexpected_delta,
                        }],
                    },
                )
                .await;

            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let resume = SessionAttachParams {
        session_id: "s-1".into(),
        last_acked_seq: Some(5),
        generation: Some(4),
    };
    match client.attach_session(&resume, None).await.unwrap_err() {
        ClientError::Protocol(error) => assert_eq!(error.code, ErrorCode::InvalidParams),
        other => panic!("expected invalid_params, got {other:?}"),
    }
    expect_internal(
        client
            .attach_session(&resume, Some(base.clone()))
            .await
            .unwrap_err(),
        "replayed through seq 6",
    );
    expect_internal(
        client
            .attach_session(&resume, Some(base))
            .await
            .unwrap_err(),
        "expected sequence 6",
    );
    expect_internal(
        client.attach_session(&resume, None).await.unwrap_err(),
        "carried no snapshot",
    );
    expect_internal(
        client.attach_session(&resume, None).await.unwrap_err(),
        "unexpected deltas",
    );
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn attached_session_rejects_sequence_gap() {
    let snapshot = session_frame(&[], 1);
    let next = session_frame(&[(0, 'X')], 2);
    let delta = delta_between(&snapshot, &next);
    let result = snapshot_attach_result("s-1", snapshot.clone(), 1, 5);
    let (client, server) = scripted_client(move |mut server| {
        let result = result.clone();
        let delta = delta.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server.reply_ok(id, &result).await;
            server
                .send_session_delta(
                    50,
                    &TerminalDeltaEnvelope {
                        session_id: "s-1".into(),
                        generation: 5,
                        seq: 3,
                        delta,
                    },
                )
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut stream = client
        .attach_session(
            &SessionAttachParams {
                session_id: "s-1".into(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .unwrap();
    expect_internal(
        stream.recv().await.unwrap_err(),
        "seq 3 skips expected seq 2",
    );
    assert_eq!(stream.seq(), 1);
    assert_eq!(frame_data(stream.frame()), frame_data(&snapshot));
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn attached_session_rejects_newer_generation() {
    let snapshot = session_frame(&[], 1);
    let next = session_frame(&[(0, 'X')], 2);
    let delta = delta_between(&snapshot, &next);
    let result = snapshot_attach_result("s-1", snapshot, 1, 5);
    let (client, server) = scripted_client(move |mut server| {
        let result = result.clone();
        let delta = delta.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server.reply_ok(id, &result).await;
            server
                .send_session_delta(
                    50,
                    &TerminalDeltaEnvelope {
                        session_id: "s-1".into(),
                        generation: 6,
                        seq: 2,
                        delta,
                    },
                )
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut stream = client
        .attach_session(
            &SessionAttachParams {
                session_id: "s-1".into(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .unwrap();
    expect_internal(
        stream.recv().await.unwrap_err(),
        "newer than attached generation",
    );
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn attached_session_resyncs_mirror_on_pushed_snapshot() {
    let initial = session_frame(&[], 1);
    let resized = sized_session_frame(6, 2, &[(0, 'R'), (11, 'Z')], 2);
    let after_resize = sized_session_frame(6, 2, &[(0, 'R'), (5, 'D'), (11, 'Z')], 3);
    let delta = delta_between(&resized, &after_resize);
    let attach = snapshot_attach_result("s-1", initial.clone(), 3, 1);
    let snapshot = TerminalSnapshotEnvelope {
        session_id: "s-1".into(),
        generation: 2,
        seq: 5,
        snapshot: TerminalFrame::from(resized.clone()),
    };
    let (client, server) = scripted_client(move |mut server| {
        let attach = attach.clone();
        let snapshot = snapshot.clone();
        let delta = delta.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server.reply_ok(id, &attach).await;
            server.send_session_snapshot(100, &snapshot).await;
            server
                .send_session_delta(
                    101,
                    &TerminalDeltaEnvelope {
                        session_id: "s-1".into(),
                        generation: 2,
                        seq: 6,
                        delta,
                    },
                )
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut stream = client
        .attach_session(
            &SessionAttachParams {
                session_id: "s-1".into(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!((stream.generation(), stream.seq()), (1, 3));
    assert_eq!(frame_data(stream.frame()), frame_data(&initial));
    assert_eq!(
        stream.recv().await.unwrap(),
        SessionUpdate::Snapshot {
            generation: 2,
            seq: 5,
        }
    );
    assert_eq!((stream.generation(), stream.seq()), (2, 5));
    assert_eq!(frame_data(stream.frame()), frame_data(&resized));
    assert_eq!(
        stream.recv().await.unwrap(),
        SessionUpdate::Delta { seq: 6 }
    );
    assert_eq!((stream.generation(), stream.seq()), (2, 6));
    assert_eq!(frame_data(stream.frame()), frame_data(&after_resize));
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn attached_session_ignores_stale_snapshots() {
    let initial = session_frame(&[(0, 'I')], 1);
    let after = session_frame(&[(0, 'I'), (1, 'A')], 2);
    let delta = delta_between(&initial, &after);
    let attach = snapshot_attach_result("s-1", initial.clone(), 3, 1);
    let (client, server) = scripted_client(move |mut server| {
        let attach = attach.clone();
        let delta = delta.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server.reply_ok(id, &attach).await;
            for (event_seq, generation, seq, cells) in [
                (110, 0, 9, vec![(0, 'O')]),
                (111, 1, 3, vec![(0, 'S')]),
                (112, 1, 2, vec![(0, 'T')]),
            ] {
                server
                    .send_session_snapshot(
                        event_seq,
                        &TerminalSnapshotEnvelope {
                            session_id: "s-1".into(),
                            generation,
                            seq,
                            snapshot: TerminalFrame::from(session_frame(&cells, 7)),
                        },
                    )
                    .await;
            }
            server
                .send_session_event(
                    113,
                    &SessionEventEnvelope {
                        session_id: "s-1".into(),
                        event: SessionEventDto::Bell,
                    },
                )
                .await;
            server
                .send_session_delta(
                    114,
                    &TerminalDeltaEnvelope {
                        session_id: "s-1".into(),
                        generation: 1,
                        seq: 4,
                        delta,
                    },
                )
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut stream = client
        .attach_session(
            &SessionAttachParams {
                session_id: "s-1".into(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        stream.recv().await.unwrap(),
        SessionUpdate::Event(SessionEventDto::Bell)
    );
    assert_eq!((stream.generation(), stream.seq()), (1, 3));
    assert_eq!(frame_data(stream.frame()), frame_data(&initial));
    assert_eq!(
        stream.recv().await.unwrap(),
        SessionUpdate::Delta { seq: 4 }
    );
    assert_eq!((stream.generation(), stream.seq()), (1, 4));
    assert_eq!(frame_data(stream.frame()), frame_data(&after));
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn attached_session_resyncs_with_same_generation_snapshot_at_higher_seq() {
    let initial = session_frame(&[(0, 'I')], 1);
    let resynced = session_frame(&[(0, 'I'), (1, 'R')], 2);
    let after = session_frame(&[(0, 'I'), (1, 'R'), (2, 'A')], 3);
    let delta = delta_between(&resynced, &after);
    let attach = snapshot_attach_result("s-1", initial.clone(), 3, 1);
    let snapshot = TerminalSnapshotEnvelope {
        session_id: "s-1".into(),
        generation: 1,
        seq: 5,
        snapshot: TerminalFrame::from(resynced.clone()),
    };
    let (client, server) = scripted_client(move |mut server| {
        let attach = attach.clone();
        let snapshot = snapshot.clone();
        let delta = delta.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server.reply_ok(id, &attach).await;
            server.send_session_snapshot(120, &snapshot).await;
            server
                .send_session_delta(
                    121,
                    &TerminalDeltaEnvelope {
                        session_id: "s-1".into(),
                        generation: 1,
                        seq: 6,
                        delta,
                    },
                )
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut stream = client
        .attach_session(
            &SessionAttachParams {
                session_id: "s-1".into(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        stream.recv().await.unwrap(),
        SessionUpdate::Snapshot {
            generation: 1,
            seq: 5,
        }
    );
    assert_eq!((stream.generation(), stream.seq()), (1, 5));
    assert_eq!(frame_data(stream.frame()), frame_data(&resynced));
    assert_eq!(
        stream.recv().await.unwrap(),
        SessionUpdate::Delta { seq: 6 }
    );
    assert_eq!(frame_data(stream.frame()), frame_data(&after));
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn attached_session_ignores_snapshot_for_other_session() {
    let initial = session_frame(&[], 1);
    let after = session_frame(&[(0, 'A')], 2);
    let delta = delta_between(&initial, &after);
    let attach = snapshot_attach_result("s-1", initial.clone(), 3, 1);
    let (client, server) = scripted_client(move |mut server| {
        let attach = attach.clone();
        let delta = delta.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server.reply_ok(id, &attach).await;
            server
                .send_session_snapshot(
                    130,
                    &TerminalSnapshotEnvelope {
                        session_id: "other".into(),
                        generation: 5,
                        seq: 20,
                        snapshot: TerminalFrame::from(session_frame(&[(0, 'O')], 9)),
                    },
                )
                .await;
            server
                .send_session_delta(
                    131,
                    &TerminalDeltaEnvelope {
                        session_id: "s-1".into(),
                        generation: 1,
                        seq: 4,
                        delta,
                    },
                )
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut stream = client
        .attach_session(
            &SessionAttachParams {
                session_id: "s-1".into(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        stream.recv().await.unwrap(),
        SessionUpdate::Delta { seq: 4 }
    );
    assert_eq!((stream.generation(), stream.seq()), (1, 4));
    assert_eq!(frame_data(stream.frame()), frame_data(&after));
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn attached_session_reports_malformed_snapshot_payload() {
    let attach = snapshot_attach_result("s-1", session_frame(&[], 1), 1, 5);
    let (client, server) = scripted_client(move |mut server| {
        let attach = attach.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server.reply_ok(id, &attach).await;
            server
                .send_event(TOPIC_TERMINAL_SNAPSHOT, 140, json!({"not": "an envelope"}))
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut stream = client
        .attach_session(
            &SessionAttachParams {
                session_id: "s-1".into(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .unwrap();
    match stream.recv().await.unwrap_err() {
        ClientError::Malformed(message) => {
            assert!(message.contains("terminal.snapshot"), "{message}");
        }
        other => panic!("expected malformed snapshot payload, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn attached_session_reports_malformed_push_payload() {
    let result = snapshot_attach_result("s-1", session_frame(&[], 1), 1, 5);
    let (client, server) = scripted_client(move |mut server| {
        let result = result.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server.reply_ok(id, &result).await;
            server
                .send_event(TOPIC_TERMINAL_DELTA, 70, json!({"not": "an envelope"}))
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut stream = client
        .attach_session(
            &SessionAttachParams {
                session_id: "s-1".into(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .unwrap();
    match stream.recv().await.unwrap_err() {
        ClientError::Malformed(message) => {
            assert!(message.contains("terminal.delta"), "{message}");
        }
        other => panic!("expected malformed payload, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn attached_session_recv_ends_when_connection_closes() {
    let result = snapshot_attach_result("s-1", session_frame(&[], 1), 1, 5);
    let (client, server) = scripted_client(move |mut server| {
        let result = result.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_SESSION_ATTACH).await;
            server.reply_ok(id, &result).await;
        }
    })
    .await;

    let mut stream = client
        .attach_session(
            &SessionAttachParams {
                session_id: "s-1".into(),
                last_acked_seq: None,
                generation: None,
            },
            None,
        )
        .await
        .unwrap();
    match stream.recv().await.unwrap_err() {
        ClientError::Closed => {}
        other => panic!("expected closed stream, got {other:?}"),
    }
    server.await.unwrap();
    client.close().await;
}

#[test]
fn attached_session_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<AttachedSession>();
}

fn agent_snapshot(session_id: &str, seq: u64, status: AgentStatusDto) -> AgentSnapshot {
    AgentSnapshot {
        session_id: session_id.to_string(),
        seq,
        status,
        agent: Some(AgentIdentity {
            id: "claude".into(),
            name: Some("Claude Code".into()),
            version: Some("2.1.0".into()),
        }),
        title: Some("fix tests".into()),
        task: Some("run cargo test".into()),
        cwd: Some("/srv/app".into()),
        exit_code: None,
        running: true,
        finished_unread: false,
        pending: Vec::new(),
        program_status: vec![ProgramStatusRecord {
            id: String::new(),
            state: ProgramStateDto::Working,
            kind: None,
            progress: Some(40),
            app: Some("claude".into()),
            title: Some("Root task".into()),
            msg: Some("Working".into()),
        }],
    }
}

fn pending_interaction(id: &str, created_seq: u64) -> PendingInteraction {
    PendingInteraction {
        id: id.to_string(),
        kind: "permission".into(),
        prompt: "Allow edit?".into(),
        created_seq,
    }
}

fn agent_envelope(snapshot: &AgentSnapshot) -> AgentChangedEnvelope {
    AgentChangedEnvelope {
        session_id: snapshot.session_id.clone(),
        seq: snapshot.seq,
        snapshot: snapshot.clone(),
    }
}

#[tokio::test]
async fn agent_rpcs_send_typed_params_and_decode_results() {
    let baseline = agent_snapshot("s-1", 4, AgentStatusDto::Blocked);
    let server_baseline = baseline.clone();
    let (client, server) = scripted_client(move |mut server| {
        let baseline = server_baseline.clone();
        async move {
            let (id, params) = server.expect_request(METHOD_AGENT_LIST).await;
            assert_eq!(params, json!({}));
            server
                .reply_ok(
                    id,
                    &AgentListResult {
                        agents: vec![baseline.clone()],
                    },
                )
                .await;

            let (id, params) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
            assert_eq!(params, json!({"session_id": "s-1"}));
            server.reply_ok(id, &baseline).await;

            let (id, params) = server.expect_request(METHOD_AGENT_RESPOND).await;
            assert_eq!(
                params,
                json!({
                    "session_id": "s-1",
                    "interaction_id": "p-1",
                    "input": {"kind": "text", "text": "always"}
                })
            );
            let resolved = AgentSnapshot {
                pending: Vec::new(),
                seq: 5,
                status: AgentStatusDto::Working,
                ..baseline.clone()
            };
            server
                .reply_ok(
                    id,
                    &AgentRespondResult {
                        snapshot: resolved.clone(),
                    },
                )
                .await;

            let (id, _) = server.expect_request(METHOD_AGENT_RESPOND).await;
            server
                .reply_error(
                    id,
                    ProtocolError::new(ErrorCode::NotFound, "interaction not found: p-2"),
                )
                .await;

            let (id, _) = server.expect_request(METHOD_AGENT_RESPOND).await;
            server
                .reply_error(
                    id,
                    ProtocolError::new(ErrorCode::InvalidParams, "unknown input kind"),
                )
                .await;

            let (id, params) = server.expect_request(METHOD_AGENT_SEEN).await;
            assert_eq!(params, json!({"session_id": "s-1"}));
            server.reply_ok(id, &OperationResult::ok()).await;

            let (id, params) = server.expect_request(METHOD_AGENT_SEEN).await;
            assert_eq!(params, json!({"session_id": "missing"}));
            server
                .reply_error(
                    id,
                    ProtocolError::new(ErrorCode::NotFound, "session not found: missing"),
                )
                .await;

            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let list = client.agent_list().await.unwrap();
    assert_eq!(list.agents, vec![baseline.clone()]);
    let snapshot = client.agent_snapshot("s-1").await.unwrap();
    assert_eq!(snapshot, baseline);
    let responded = client
        .agent_respond("s-1", "p-1", SessionInput::text("always"))
        .await
        .unwrap();
    assert_eq!(responded.snapshot.seq, 5);
    assert_eq!(responded.snapshot.status, AgentStatusDto::Working);
    assert!(responded.snapshot.pending.is_empty());
    match client
        .agent_respond("s-1", "p-2", SessionInput::text("always"))
        .await
        .unwrap_err()
    {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::NotFound);
            assert_eq!(error.message, "interaction not found: p-2");
        }
        other => panic!("expected not_found, got {other:?}"),
    }
    match client
        .agent_respond("s-1", "p-1", SessionInput::text("always"))
        .await
        .unwrap_err()
    {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::InvalidParams);
            assert_eq!(error.message, "unknown input kind");
        }
        other => panic!("expected invalid_params, got {other:?}"),
    }
    client.agent_seen("s-1").await.unwrap();
    match client.agent_seen("missing").await.unwrap_err() {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::NotFound);
            assert_eq!(error.message, "session not found: missing");
        }
        other => panic!("expected not_found, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn watch_agent_starts_from_snapshot_and_keeps_followup_push() {
    let baseline = agent_snapshot("s-1", 5, AgentStatusDto::Blocked);
    let pushed = AgentSnapshot {
        pending: vec![pending_interaction("p-1", 6)],
        seq: 6,
        status: AgentStatusDto::Waiting,
        ..baseline.clone()
    };
    let server_baseline = baseline.clone();
    let server_pushed = pushed.clone();
    let (client, server) = scripted_client(move |mut server| {
        let baseline = server_baseline.clone();
        let pushed = server_pushed.clone();
        async move {
            let (id, params) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
            assert_eq!(params, json!({"session_id": "s-1"}));
            server.reply_ok(id, &baseline).await;
            // Sent immediately after the response: the receiver must have
            // been registered before the request.
            server
                .send_agent_changed(80, &agent_envelope(&pushed))
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut watch = client.watch_agent("s-1").await.unwrap();
    assert_eq!(watch.session_id(), "s-1");
    assert_eq!(watch.snapshot(), &baseline);
    let update = watch.recv().await.unwrap();
    assert_eq!(update, pushed);
    assert_eq!(watch.snapshot(), &pushed);
    assert_eq!(watch.snapshot().program_status.len(), 1);
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn agent_snapshot_and_push_preserve_program_status_records() {
    let mut baseline = agent_snapshot("s-1", 1, AgentStatusDto::Blocked);
    baseline.program_status = vec![
        ProgramStatusRecord {
            id: String::new(),
            state: ProgramStateDto::Blocked,
            kind: Some("permission".into()),
            progress: None,
            app: Some("claude".into()),
            title: None,
            msg: Some("Allow edit?".into()),
        },
        ProgramStatusRecord {
            id: "task/child".into(),
            state: ProgramStateDto::Working,
            kind: None,
            progress: Some(60),
            app: None,
            title: Some("Nested".into()),
            msg: None,
        },
    ];
    let pushed = AgentSnapshot {
        seq: 2,
        status: AgentStatusDto::Working,
        program_status: vec![ProgramStatusRecord {
            id: "task/child".into(),
            state: ProgramStateDto::Done,
            kind: None,
            progress: None,
            app: None,
            title: Some("Nested".into()),
            msg: Some("Finished".into()),
        }],
        ..baseline.clone()
    };
    let server_baseline = baseline.clone();
    let server_pushed = pushed.clone();
    let (client, server) = scripted_client(move |mut server| {
        let baseline = server_baseline.clone();
        let pushed = server_pushed.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
            server.reply_ok(id, &baseline).await;
            server
                .send_agent_changed(40, &agent_envelope(&pushed))
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut watch = client.watch_agent("s-1").await.unwrap();
    assert_eq!(watch.snapshot().program_status, baseline.program_status);
    assert_eq!(watch.snapshot().program_status[0].id, "");
    assert_eq!(
        watch.snapshot().program_status[1].progress,
        Some(60),
        "progress is preserved"
    );
    let update = watch.recv().await.unwrap();
    assert_eq!(update, pushed);
    assert_eq!(update.program_status.len(), 1);
    assert_eq!(update.program_status[0].state, ProgramStateDto::Done);
    assert_eq!(update.program_status[0].msg.as_deref(), Some("Finished"));
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn watch_agent_ignores_other_topics_sessions_and_stale_seq() {
    let baseline = agent_snapshot("s-1", 4, AgentStatusDto::Idle);
    let other_session = agent_snapshot("other", 100, AgentStatusDto::Exited);
    let stale = AgentSnapshot {
        seq: 4,
        status: AgentStatusDto::Error,
        ..baseline.clone()
    };
    let gap = AgentSnapshot {
        pending: vec![pending_interaction("p-2", 8)],
        seq: 8,
        status: AgentStatusDto::Blocked,
        ..baseline.clone()
    };
    let duplicate = AgentSnapshot {
        seq: 8,
        status: AgentStatusDto::Idle,
        ..baseline.clone()
    };
    let behind = AgentSnapshot {
        seq: 7,
        status: AgentStatusDto::Idle,
        ..baseline.clone()
    };
    let next = AgentSnapshot {
        pending: Vec::new(),
        seq: 11,
        status: AgentStatusDto::Working,
        ..baseline.clone()
    };
    let server_baseline = baseline.clone();
    let server_other = AgentChangedEnvelope {
        session_id: other_session.session_id.clone(),
        seq: other_session.seq,
        snapshot: other_session,
    };
    let (client, server) = scripted_client(move |mut server| {
        let baseline = server_baseline.clone();
        let other = server_other.clone();
        let stale = stale.clone();
        let gap = gap.clone();
        let duplicate = duplicate.clone();
        let behind = behind.clone();
        let next = next.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
            server.reply_ok(id, &baseline).await;
            server
                .send_event(TOPIC_FILES_CHANGED, 90, json!({"workspace_id": "ws"}))
                .await;
            server.send_agent_changed(91, &other).await;
            server.send_agent_changed(92, &agent_envelope(&stale)).await;
            let mut older = agent_envelope(&stale);
            older.seq = 3;
            older.snapshot.seq = 3;
            server.send_agent_changed(93, &older).await;
            server.send_agent_changed(94, &agent_envelope(&gap)).await;
            server
                .send_agent_changed(95, &agent_envelope(&duplicate))
                .await;
            server
                .send_agent_changed(96, &agent_envelope(&behind))
                .await;
            server.send_agent_changed(97, &agent_envelope(&next)).await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut watch = client.watch_agent("s-1").await.unwrap();
    assert_eq!(watch.snapshot(), &baseline);
    // Seq 8 skips over 5..7, which is accepted as a complete snapshot.
    let update = watch.recv().await.unwrap();
    assert_eq!(update.seq, 8);
    assert_eq!(update.status, AgentStatusDto::Blocked);
    assert_eq!(update.pending, vec![pending_interaction("p-2", 8)]);
    assert_eq!(watch.snapshot(), &update);
    let update = watch.recv().await.unwrap();
    assert_eq!(update.seq, 11);
    assert_eq!(update.status, AgentStatusDto::Working);
    assert!(update.pending.is_empty());
    assert_eq!(watch.snapshot(), &update);
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn watch_agent_reports_malformed_changed_payload() {
    let baseline = agent_snapshot("s-1", 1, AgentStatusDto::Starting);
    let (client, server) = scripted_client(move |mut server| {
        let baseline = baseline.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
            server.reply_ok(id, &baseline).await;
            server
                .send_event(TOPIC_AGENT_CHANGED, 10, json!({"not": "an envelope"}))
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut watch = client.watch_agent("s-1").await.unwrap();
    match watch.recv().await.unwrap_err() {
        ClientError::Malformed(message) => {
            assert!(message.contains("agent.changed"), "{message}");
        }
        other => panic!("expected malformed agent.changed payload, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn watch_agent_rejects_inconsistent_envelopes() {
    let baseline = agent_snapshot("s-1", 3, AgentStatusDto::Idle);
    let wrong_session = agent_snapshot("other", 5, AgentStatusDto::Working);
    let mismatched_seq = AgentSnapshot {
        seq: 6,
        status: AgentStatusDto::Working,
        ..baseline.clone()
    };
    let server_baseline = baseline.clone();
    let server_wrong_session = wrong_session.clone();
    let server_mismatched_seq = mismatched_seq.clone();
    let (client, server) = scripted_client(move |mut server| {
        let baseline = server_baseline.clone();
        let wrong_session = server_wrong_session.clone();
        let mismatched_seq = server_mismatched_seq.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
            server.reply_ok(id, &baseline).await;
            server
                .send_agent_changed(
                    20,
                    &AgentChangedEnvelope {
                        session_id: "s-1".into(),
                        seq: 5,
                        snapshot: wrong_session,
                    },
                )
                .await;
            server
                .send_agent_changed(
                    21,
                    &AgentChangedEnvelope {
                        session_id: "s-1".into(),
                        seq: 7,
                        snapshot: mismatched_seq,
                    },
                )
                .await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let mut watch = client.watch_agent("s-1").await.unwrap();
    match watch.recv().await.unwrap_err() {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::Internal);
            assert!(error.message.contains("belongs to session"), "{error:?}");
        }
        other => panic!("expected session mismatch violation, got {other:?}"),
    }
    match watch.recv().await.unwrap_err() {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::Internal);
            assert!(error.message.contains("snapshot seq"), "{error:?}");
        }
        other => panic!("expected seq mismatch violation, got {other:?}"),
    }
    assert_eq!(watch.snapshot(), &baseline);
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn watch_agent_rejects_baseline_for_other_session() {
    let baseline = agent_snapshot("other", 2, AgentStatusDto::Idle);
    let (client, server) = scripted_client(move |mut server| {
        let baseline = baseline.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
            server.reply_ok(id, &baseline).await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    match client.watch_agent("s-1").await.unwrap_err() {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::Internal);
            assert!(error.message.contains("agent.snapshot"), "{error:?}");
        }
        other => panic!("expected baseline session violation, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn watch_agent_recv_ends_when_connection_closes() {
    let baseline = agent_snapshot("s-1", 1, AgentStatusDto::Idle);
    let (client, server) = scripted_client(move |mut server| {
        let baseline = baseline.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
            server.reply_ok(id, &baseline).await;
        }
    })
    .await;

    let mut watch = client.watch_agent("s-1").await.unwrap();
    match watch.recv().await.unwrap_err() {
        ClientError::Closed => {}
        other => panic!("expected closed stream, got {other:?}"),
    }
    server.await.unwrap();
    client.close().await;
}

#[tokio::test]
async fn watch_agent_reconnect_uses_fresh_baseline_with_pending() {
    let initial = agent_snapshot("s-1", 2, AgentStatusDto::Working);
    let server_initial = initial.clone();
    let (client, server) = scripted_client(move |mut server| {
        let initial = server_initial.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
            server.reply_ok(id, &initial).await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;
    let watch = client.watch_agent("s-1").await.unwrap();
    assert!(watch.snapshot().pending.is_empty());
    client.close().await;
    server.await.unwrap();

    let reconnected = AgentSnapshot {
        pending: vec![pending_interaction("p-9", 7)],
        seq: 7,
        status: AgentStatusDto::Blocked,
        ..initial
    };
    let server_reconnected = reconnected.clone();
    let (client, server) = scripted_client(move |mut server| {
        let reconnected = server_reconnected.clone();
        async move {
            let (id, _) = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
            server.reply_ok(id, &reconnected).await;
            let methods = server.drain_until_goodbye().await;
            assert!(methods.is_empty(), "unexpected requests: {methods:?}");
        }
    })
    .await;

    let watch = client.watch_agent("s-1").await.unwrap();
    assert_eq!(watch.snapshot(), &reconnected);
    assert_eq!(
        watch.snapshot().pending,
        vec![pending_interaction("p-9", 7)]
    );
    client.close().await;
    server.await.unwrap();
}

#[test]
fn agent_watch_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<AgentWatch>();
}

#[tokio::test]
async fn host_typed_api_round_trips_and_passes_errors() {
    let (client, server) = scripted_client(|mut server| async move {
        let (id, params) = server.expect_request(METHOD_HOST_INFO).await;
        assert_eq!(params, json!({}));
        server
            .reply_ok(
                id,
                &HostInfoResult {
                    home: "/home/dev".into(),
                },
            )
            .await;

        let (id, params) = server.expect_request(METHOD_HOST_LIST_DIRS).await;
        assert_eq!(params, json!({"path": "/home/dev"}));
        server
            .reply_ok(
                id,
                &HostListDirsResult {
                    path: "/home/dev".into(),
                    dirs: vec![HostDirEntry {
                        name: "src".into(),
                        path: "/home/dev/src".into(),
                    }],
                },
            )
            .await;

        let (id, params) = server.expect_request(METHOD_HOST_CANONICAL_DIR).await;
        assert_eq!(params, json!({"path": "/home/dev/link"}));
        server
            .reply_ok(
                id,
                &HostDirResult {
                    path: "/home/dev/real".into(),
                },
            )
            .await;

        let (id, params) = server.expect_request(METHOD_HOST_CANONICAL_DIR).await;
        assert_eq!(params, json!({"path": "/missing"}));
        server
            .reply_error(
                id,
                ProtocolError::new(ErrorCode::NotFound, "not found: /missing"),
            )
            .await;

        let (id, params) = server.expect_request(METHOD_HOST_LIST_DIRS).await;
        assert_eq!(params, json!({"path": "/home/dev/file.txt"}));
        server
            .reply_error(
                id,
                ProtocolError::new(
                    ErrorCode::NotADirectory,
                    "not a directory: /home/dev/file.txt",
                ),
            )
            .await;
    })
    .await;

    let info = client.host_info().await.unwrap();
    assert_eq!(info.home, "/home/dev");
    let listing = client.host_list_dirs("/home/dev").await.unwrap();
    assert_eq!(listing.path, "/home/dev");
    assert_eq!(
        listing.dirs,
        vec![HostDirEntry {
            name: "src".into(),
            path: "/home/dev/src".into(),
        }]
    );
    let canonical = client.host_canonical_dir("/home/dev/link").await.unwrap();
    assert_eq!(canonical.path, "/home/dev/real");
    match client.host_canonical_dir("/missing").await.unwrap_err() {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::NotFound);
            assert_eq!(error.message, "not found: /missing");
        }
        other => panic!("expected not_found, got {other:?}"),
    }
    match client
        .host_list_dirs("/home/dev/file.txt")
        .await
        .unwrap_err()
    {
        ClientError::Protocol(error) => assert_eq!(error.code, ErrorCode::NotADirectory),
        other => panic!("expected not_a_directory, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn host_typed_api_reports_malformed_results() {
    let (client, server) = scripted_client(|mut server| async move {
        let (id, _) = server.expect_request(METHOD_HOST_INFO).await;
        server.reply_ok(id, &json!({"home": 5})).await;

        let (id, _) = server.expect_request(METHOD_HOST_LIST_DIRS).await;
        server.reply_ok(id, &json!({"path": "/srv"})).await;

        let (id, _) = server.expect_request(METHOD_HOST_CANONICAL_DIR).await;
        server.reply_ok(id, &json!({"path": null})).await;
    })
    .await;

    let cases = [
        (client.host_info().await.unwrap_err(), METHOD_HOST_INFO),
        (
            client.host_list_dirs("/srv").await.unwrap_err(),
            METHOD_HOST_LIST_DIRS,
        ),
        (
            client.host_canonical_dir("/srv").await.unwrap_err(),
            METHOD_HOST_CANONICAL_DIR,
        ),
    ];
    for (error, method) in cases {
        match error {
            ClientError::Malformed(message) => {
                assert!(message.contains(method), "{message}");
            }
            other => panic!("expected malformed {method} result, got {other:?}"),
        }
    }
    client.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn agent_discover_round_trips_and_surfaces_errors_and_malformed_results() {
    let result = AgentDiscoveryResult {
        agents: vec![
            AgentDiscoveryEntry {
                id: "claude".into(),
                installed: true,
                path: Some("/usr/local/bin/claude".into()),
                version: Some("2.1.0".into()),
                health: AgentHealthDto::Ok,
            },
            AgentDiscoveryEntry {
                id: "codex".into(),
                installed: false,
                path: None,
                version: None,
                health: AgentHealthDto::Missing,
            },
        ],
    };
    let expected = result.clone();
    let (client, server) = scripted_client(move |mut server| async move {
        let (id, params) = server.expect_request(METHOD_AGENT_DISCOVER).await;
        assert_eq!(params, json!({}));
        server.reply_ok(id, &result).await;

        let (id, params) = server.expect_request(METHOD_AGENT_DISCOVER).await;
        assert_eq!(params, json!({"for_chat": true}));
        server.reply_ok(id, &result).await;

        let (id, params) = server.expect_request(METHOD_AGENT_DISCOVER).await;
        assert_eq!(params, json!({}));
        server
            .reply_error(
                id,
                ProtocolError::new(ErrorCode::PermissionDenied, "discovery denied"),
            )
            .await;

        let (id, params) = server.expect_request(METHOD_AGENT_DISCOVER).await;
        assert_eq!(params, json!({}));
        server
            .reply_ok(
                id,
                &json!({"agents": [{"id": "claude", "installed": true}]}),
            )
            .await;
    })
    .await;

    let discovered = client.agent_discover().await.unwrap();
    assert_eq!(discovered, expected);
    assert_eq!(client.agent_discover_for_chat().await.unwrap(), expected);
    assert_eq!(discovered.agents[1].path, None);
    assert_eq!(discovered.agents[1].version, None);
    match client.agent_discover().await.unwrap_err() {
        ClientError::Protocol(error) => {
            assert_eq!(error.code, ErrorCode::PermissionDenied);
            assert_eq!(error.message, "discovery denied");
        }
        other => panic!("expected permission_denied, got {other:?}"),
    }
    match client.agent_discover().await.unwrap_err() {
        ClientError::Malformed(message) => {
            assert!(message.contains(METHOD_AGENT_DISCOVER), "{message}");
        }
        other => panic!("expected malformed agent.discover result, got {other:?}"),
    }
    client.close().await;
    server.await.unwrap();
}
