//! Chunked uploads and downloads, progress and resumable transfer cancellation.

use super::files::write_result_from_protocol;
use super::{ServerFs, cancellation, ensure_operation, map_client_error, pending};
use crate::backend::FsReply;
use cob_fs::{Cancellation, FileBytes as FsFileBytes, FsError, WriteResult};
use cob_server_protocol::{
    DownloadBeginParams, DownloadBeginResult, UploadBeginParams, decode_file_bytes,
};

impl ServerFs {
    /// Upload raw bytes in chunks with progress and cooperative cancellation.
    ///
    /// Progress receives `(received, total)`. A pre-cancelled transfer returns
    /// [`transfer_cancelled`] without opening a session; a failure or
    /// cancellation after `files.upload.begin` sends `files.upload.cancel`
    /// before returning so the server discards its staged upload.
    pub(crate) fn upload_bytes<P>(
        &self,
        path: &str,
        bytes: &[u8],
        expected_etag: Option<&str>,
        force: bool,
        cancel: Option<Cancellation>,
        progress: P,
    ) -> FsReply<WriteResult>
    where
        P: FnMut(u64, u64) + Send + 'static,
    {
        let backend = self.clone();
        let path = path.to_string();
        let bytes = bytes.to_vec();
        let expected_etag = expected_etag.map(str::to_string);
        pending(async move {
            let mut progress = progress;
            if is_cancelled(&cancel) {
                return Err(transfer_cancelled());
            }
            let total = bytes.len() as u64;
            let begin = backend
                .client
                .upload_begin(&UploadBeginParams {
                    workspace_id: backend.workspace.id.clone(),
                    path: path.clone(),
                    size: Some(total),
                    expected_etag,
                    force,
                    idempotency_key: None,
                })
                .await
                .map_err(|error| map_client_error(error, &path))?;
            if is_cancelled(&cancel) {
                let _ = backend.client.upload_cancel(&begin.upload_id).await;
                return Err(transfer_cancelled());
            }
            let chunk_size = usize::try_from(begin.chunk_size)
                .unwrap_or(usize::MAX)
                .max(1);
            let mut offset = 0usize;
            while offset < bytes.len() {
                if is_cancelled(&cancel) {
                    let _ = backend.client.upload_cancel(&begin.upload_id).await;
                    return Err(transfer_cancelled());
                }
                let end = offset.saturating_add(chunk_size).min(bytes.len());
                let chunk = &bytes[offset..end];
                let uploaded = match wait_for_request(
                    backend
                        .client
                        .upload_chunk(&begin.upload_id, offset as u64, chunk, None),
                    cancel.as_ref(),
                )
                .await
                {
                    None => {
                        let _ = backend.client.upload_cancel(&begin.upload_id).await;
                        return Err(transfer_cancelled());
                    }
                    Some(Ok(progress)) => progress,
                    Some(Err(error)) => {
                        let _ = backend.client.upload_cancel(&begin.upload_id).await;
                        return Err(map_client_error(error, &path));
                    }
                };
                if uploaded.received != end as u64 {
                    let _ = backend.client.upload_cancel(&begin.upload_id).await;
                    return Err(FsError::Io(format!(
                        "server reported {} received bytes after uploading {} bytes",
                        uploaded.received, end
                    )));
                }
                offset = end;
                progress(offset as u64, total);
            }
            if is_cancelled(&cancel) {
                let _ = backend.client.upload_cancel(&begin.upload_id).await;
                return Err(transfer_cancelled());
            }
            match backend.client.upload_finish(&begin.upload_id, None).await {
                Ok(written) => Ok(write_result_from_protocol(written)),
                Err(error) => {
                    let _ = backend.client.upload_cancel(&begin.upload_id).await;
                    Err(map_client_error(error, &path))
                }
            }
        })
    }

    /// Open a resumable download session for `path` and return its pinned
    /// revision metadata. Keep the result to pass to [`Self::resume_download`],
    /// which copies the session's `etag` and `mtime` onto the downloaded file.
    pub(crate) fn begin_download(&self, path: &str) -> FsReply<DownloadBeginResult> {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            backend
                .client
                .download_begin(&DownloadBeginParams {
                    workspace_id: backend.workspace.id.clone(),
                    path: path.clone(),
                })
                .await
                .map_err(|error| map_client_error(error, &path))
        })
    }

    /// Continue an open download `session` from the contiguous `partial`
    /// prefix using the client resume loop.
    ///
    /// Progress receives `(transferred, size)`, starting with
    /// `(partial.len(), size)` and then once per received chunk. A
    /// pre-cancelled call returns [`transfer_cancelled`] without sending a
    /// request. Unlike [`Self::download_bytes`], protocol, transfer and
    /// chunk-validation errors keep the server session open so the caller can
    /// retry with the same `session`; cooperative cancellation observed through
    /// `wait_for_request` also keeps the session open and does not send
    /// `files.download.cancel`. Call [`Self::download_cancel`] to release it.
    pub(crate) fn resume_download<P>(
        &self,
        session: &DownloadBeginResult,
        partial: &[u8],
        cancel: Option<Cancellation>,
        progress: P,
    ) -> FsReply<FsFileBytes>
    where
        P: FnMut(u64, u64) + Send + 'static,
    {
        let backend = self.clone();
        let session = session.clone();
        let partial = partial.to_vec();
        pending(async move {
            let mut progress = progress;
            if is_cancelled(&cancel) {
                return Err(transfer_cancelled());
            }
            progress(partial.len() as u64, session.size);
            let path = session.path.clone();
            let resumed = wait_for_request(
                backend.client.resume_download_with_progress(
                    &session.download_id,
                    &partial,
                    |transferred, size| progress(transferred, size),
                ),
                cancel.as_ref(),
            )
            .await;
            match resumed {
                None => Err(transfer_cancelled()),
                Some(Ok(resumed)) => Ok(FsFileBytes {
                    path: resumed.path,
                    bytes: resumed.bytes,
                    etag: session.etag,
                    mtime: session.mtime,
                    size: resumed.size,
                }),
                Some(Err(error)) => Err(map_client_error(error, &path)),
            }
        })
    }

    /// Cancel an open download session created by [`Self::begin_download`].
    /// An unknown or already-closed id succeeds as a no-op on the server.
    pub(crate) fn download_cancel(&self, download_id: &str) -> FsReply<()> {
        let backend = self.clone();
        let download_id = download_id.to_string();
        pending(async move {
            let result = backend
                .client
                .download_cancel(&download_id)
                .await
                .map_err(|error| map_client_error(error, &download_id))?;
            ensure_operation(result, "download cancel")
        })
    }

    /// Download a file in chunks with progress and cooperative cancellation.
    ///
    /// Progress receives `(transferred, size)` where `size` is the pinned
    /// revision size from `files.download.begin`. A pre-cancelled download
    /// returns [`transfer_cancelled`] without opening a session; a failure or
    /// cancellation after the session is opened sends `files.download.cancel`
    /// before returning.
    pub(crate) fn download_bytes<P>(
        &self,
        path: &str,
        cancel: Option<Cancellation>,
        progress: P,
    ) -> FsReply<FsFileBytes>
    where
        P: FnMut(u64, u64) + Send + 'static,
    {
        let backend = self.clone();
        let path = path.to_string();
        pending(async move {
            let mut progress = progress;
            if is_cancelled(&cancel) {
                return Err(transfer_cancelled());
            }
            let begin = backend
                .client
                .download_begin(&DownloadBeginParams {
                    workspace_id: backend.workspace.id.clone(),
                    path: path.clone(),
                })
                .await
                .map_err(|error| map_client_error(error, &path))?;
            let chunk_size = u64::from(begin.chunk_size.max(1));
            let mut bytes = Vec::new();
            let mut offset = 0u64;
            loop {
                if is_cancelled(&cancel) {
                    let _ = backend.client.download_cancel(&begin.download_id).await;
                    return Err(transfer_cancelled());
                }
                let length = if offset < begin.size {
                    (begin.size - offset).min(chunk_size)
                } else {
                    chunk_size
                };
                let length = u32::try_from(length).unwrap_or(u32::MAX);
                let chunk = match wait_for_request(
                    backend
                        .client
                        .download_chunk(&begin.download_id, offset, length),
                    cancel.as_ref(),
                )
                .await
                {
                    None => {
                        let _ = backend.client.download_cancel(&begin.download_id).await;
                        return Err(transfer_cancelled());
                    }
                    Some(Ok(chunk)) => chunk,
                    Some(Err(error)) => {
                        let _ = backend.client.download_cancel(&begin.download_id).await;
                        return Err(map_client_error(error, &path));
                    }
                };
                let data = match decode_file_bytes(&chunk.data) {
                    Ok(data) => data,
                    Err(error) => {
                        let _ = backend.client.download_cancel(&begin.download_id).await;
                        return Err(FsError::Io(error.message));
                    }
                };
                if chunk.offset != offset {
                    let _ = backend.client.download_cancel(&begin.download_id).await;
                    return Err(FsError::Io(format!(
                        "server returned chunk at {} while {} was requested",
                        chunk.offset, offset
                    )));
                }
                let received = data.len() as u64;
                if offset.saturating_add(received) > begin.size {
                    let _ = backend.client.download_cancel(&begin.download_id).await;
                    return Err(FsError::Io(format!(
                        "server returned more bytes than the {} byte file",
                        begin.size
                    )));
                }
                bytes.extend_from_slice(&data);
                offset = offset.saturating_add(received);
                if received > 0 {
                    progress(offset, begin.size);
                }
                if chunk.eof || received == 0 {
                    break;
                }
            }
            if is_cancelled(&cancel) {
                let _ = backend.client.download_cancel(&begin.download_id).await;
                return Err(transfer_cancelled());
            }
            match backend.client.download_finish(&begin.download_id).await {
                Ok(result) => {
                    if let Err(error) = ensure_operation(result, "download") {
                        let _ = backend.client.download_cancel(&begin.download_id).await;
                        return Err(error);
                    }
                }
                Err(error) => {
                    let _ = backend.client.download_cancel(&begin.download_id).await;
                    return Err(map_client_error(error, &path));
                }
            }
            Ok(FsFileBytes {
                path: begin.path,
                bytes,
                etag: begin.etag,
                mtime: begin.mtime,
                size: begin.size,
            })
        })
    }
}

fn is_cancelled(cancel: &Option<Cancellation>) -> bool {
    cancel.as_ref().is_some_and(|token| token.is_cancelled())
}

fn transfer_cancelled() -> FsError {
    FsError::Io("transfer cancelled".to_string())
}

/// Transfers have a separate session-level cancellation protocol.
async fn wait_for_request<F: std::future::Future>(
    future: F,
    cancel: Option<&Cancellation>,
) -> Option<F::Output> {
    if cancel.is_some_and(Cancellation::is_cancelled) {
        return None;
    }
    tokio::select! {
        biased;
        output = future => Some(output),
        _ = cancellation(cancel) => None,
    }
}
