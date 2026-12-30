use super::{ScriptServer, scripted_client};
use crate::ClientError;
use cob_server_protocol::{
    DownloadChunkParams, DownloadFinishParams, DownloadStatusParams, DownloadStatusResult,
    ErrorCode, FileChunk, METHOD_FILES_DOWNLOAD_CHUNK, METHOD_FILES_DOWNLOAD_FINISH,
    METHOD_FILES_DOWNLOAD_STATUS, OperationResult, ProtocolError, encode_file_bytes,
};

const DOWNLOAD_ID: &str = "download-1";

fn download_status_result(size: u64, chunk_size: u32, transferred: u64) -> DownloadStatusResult {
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
        .resume_download_with_progress(DOWNLOAD_ID, b"", |done, total| progress.push((done, total)))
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
        .resume_download_with_progress(DOWNLOAD_ID, b"", |done, total| progress.push((done, total)))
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
        .resume_download_with_progress(DOWNLOAD_ID, b"", |done, total| progress.push((done, total)))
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
