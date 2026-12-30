//! Chunked upload and download RPCs with validation and resumable progress.

use super::{Client, ClientError};
use cob_server_protocol::{
    DownloadBeginParams, DownloadBeginResult, DownloadCancelParams, DownloadChunkParams,
    DownloadFinishParams, DownloadStatusParams, DownloadStatusResult, ErrorCode, FileBytes,
    FileChunk, FileWriteResult, METHOD_FILES_DOWNLOAD_BEGIN, METHOD_FILES_DOWNLOAD_CANCEL,
    METHOD_FILES_DOWNLOAD_CHUNK, METHOD_FILES_DOWNLOAD_FINISH, METHOD_FILES_DOWNLOAD_STATUS,
    METHOD_FILES_UPLOAD_BEGIN, METHOD_FILES_UPLOAD_CANCEL, METHOD_FILES_UPLOAD_CHUNK,
    METHOD_FILES_UPLOAD_FINISH, METHOD_FILES_UPLOAD_STATUS, OperationResult, ProtocolError,
    UploadBeginParams, UploadBeginResult, UploadCancelParams, UploadChunkParams,
    UploadFinishParams, UploadProgress, UploadStatusParams, UploadStatusResult, decode_file_bytes,
    encode_file_bytes,
};

/// Complete file bytes returned by [`Client::resume_download`].
///
/// [`DownloadStatusResult`] does not carry the pinned revision's `etag` or
/// `mtime`; callers that need them must keep the result of their earlier
/// [`Client::download_begin`] call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumedDownload {
    pub workspace_id: String,
    pub path: String,
    pub size: u64,
    pub bytes: Vec<u8>,
}

impl Client {
    /// Open a chunked upload session. Repeating the same parameters with the same
    /// `idempotency_key` returns the original session instead of opening a new
    /// one; use [`Self::upload_status`] to read its current progress.
    pub async fn upload_begin(
        &self,
        params: &UploadBeginParams,
    ) -> Result<UploadBeginResult, ClientError> {
        self.request_typed(METHOD_FILES_UPLOAD_BEGIN, params).await
    }

    /// Read the current received offset of an open upload session.
    pub async fn upload_status(&self, upload_id: &str) -> Result<UploadStatusResult, ClientError> {
        self.request_typed(
            METHOD_FILES_UPLOAD_STATUS,
            &UploadStatusParams {
                upload_id: upload_id.to_string(),
            },
        )
        .await
    }

    /// Append bytes at `offset`; an identical retry of already-received bytes
    /// is accepted as a no-op by the server. The optional idempotency key
    /// replays the cached progress for an identical chunk request.
    pub async fn upload_chunk(
        &self,
        upload_id: &str,
        offset: u64,
        bytes: &[u8],
        idempotency_key: Option<&str>,
    ) -> Result<UploadProgress, ClientError> {
        self.request_typed(
            METHOD_FILES_UPLOAD_CHUNK,
            &UploadChunkParams {
                upload_id: upload_id.to_string(),
                offset,
                data: encode_file_bytes(bytes),
                idempotency_key: idempotency_key.map(str::to_string),
            },
        )
        .await
    }

    /// Finish an upload session and return its write metadata.
    pub async fn upload_finish(
        &self,
        upload_id: &str,
        idempotency_key: Option<&str>,
    ) -> Result<FileWriteResult, ClientError> {
        self.request_typed(
            METHOD_FILES_UPLOAD_FINISH,
            &UploadFinishParams {
                upload_id: upload_id.to_string(),
                idempotency_key: idempotency_key.map(str::to_string),
            },
        )
        .await
    }

    /// Cancel an open upload session and discard its staged bytes. Cancelling
    /// an unknown or already-finished session also succeeds without effect.
    pub async fn upload_cancel(&self, upload_id: &str) -> Result<OperationResult, ClientError> {
        self.request_typed(
            METHOD_FILES_UPLOAD_CANCEL,
            &UploadCancelParams {
                upload_id: upload_id.to_string(),
            },
        )
        .await
    }

    /// Upload raw bytes with the chunked transfer RPCs and return the final
    /// write metadata. A failed transfer cancels its server-side session.
    pub async fn upload_bytes(
        &self,
        workspace_id: &str,
        path: &str,
        bytes: &[u8],
        expected_etag: Option<&str>,
        force: bool,
    ) -> Result<FileWriteResult, ClientError> {
        let begin = self
            .upload_begin(&UploadBeginParams {
                workspace_id: workspace_id.to_string(),
                path: path.to_string(),
                size: Some(bytes.len() as u64),
                expected_etag: expected_etag.map(str::to_string),
                force,
                idempotency_key: None,
            })
            .await?;
        let chunk_size = usize::try_from(begin.chunk_size)
            .unwrap_or(usize::MAX)
            .max(1);
        let mut offset = 0usize;
        for chunk in bytes.chunks(chunk_size) {
            let result = self
                .upload_chunk(&begin.upload_id, offset as u64, chunk, None)
                .await;
            if let Err(error) = result {
                let _ = self.upload_cancel(&begin.upload_id).await;
                return Err(error);
            }
            offset += chunk.len();
        }
        self.upload_finish(&begin.upload_id, None).await
    }

    /// Continue an open upload session using the complete `bytes` payload,
    /// starting at the server's reported `received` offset, then finish it.
    /// Unlike [`Self::upload_bytes`], errors leave the session open so a later
    /// call can resume again.
    pub async fn resume_upload(
        &self,
        upload_id: &str,
        bytes: &[u8],
    ) -> Result<FileWriteResult, ClientError> {
        let status = self.upload_status(upload_id).await?;
        let mut offset = usize::try_from(status.received).map_err(|_| {
            ClientError::Protocol(ProtocolError::new(
                ErrorCode::InvalidParams,
                "received byte count exceeds the local buffer",
            ))
        })?;
        if offset > bytes.len() {
            return Err(ClientError::Protocol(ProtocolError::new(
                ErrorCode::InvalidParams,
                format!(
                    "upload already received {offset} bytes, more than the supplied {}",
                    bytes.len()
                ),
            )));
        }
        if let Some(expected) = &status.prefix_sha1 {
            use sha1::{Digest, Sha1};
            let actual: String = Sha1::digest(&bytes[..offset])
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            if &actual != expected || status.size.is_some_and(|size| size != bytes.len() as u64) {
                return Err(ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Conflict,
                    "upload source differs from the staged prefix or declared size",
                )));
            }
        }
        let chunk_size = usize::try_from(status.chunk_size)
            .unwrap_or(usize::MAX)
            .max(1);
        while offset < bytes.len() {
            let end = offset.saturating_add(chunk_size).min(bytes.len());
            let previous = offset;
            let progress = self
                .upload_chunk(upload_id, offset as u64, &bytes[offset..end], None)
                .await?;
            offset = usize::try_from(progress.received).map_err(|_| {
                ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Internal,
                    "server reported an invalid upload offset",
                ))
            })?;
            if offset <= previous {
                return Err(ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Internal,
                    "server did not advance the upload offset",
                )));
            }
        }
        self.upload_finish(upload_id, None).await
    }

    /// Open a range-download session pinned to the file's current revision.
    pub async fn download_begin(
        &self,
        params: &DownloadBeginParams,
    ) -> Result<DownloadBeginResult, ClientError> {
        self.request_typed(METHOD_FILES_DOWNLOAD_BEGIN, params)
            .await
    }

    /// Read one range from an open download session.
    pub async fn download_chunk(
        &self,
        download_id: &str,
        offset: u64,
        length: u32,
    ) -> Result<FileChunk, ClientError> {
        self.request_typed(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &DownloadChunkParams {
                download_id: download_id.to_string(),
                offset,
                length,
            },
        )
        .await
    }

    /// Read the current transferred byte count of an open download session.
    pub async fn download_status(
        &self,
        download_id: &str,
    ) -> Result<DownloadStatusResult, ClientError> {
        self.request_typed(
            METHOD_FILES_DOWNLOAD_STATUS,
            &DownloadStatusParams {
                download_id: download_id.to_string(),
            },
        )
        .await
    }

    /// Finish a download session and release its pinned revision.
    pub async fn download_finish(&self, download_id: &str) -> Result<OperationResult, ClientError> {
        self.request_typed(
            METHOD_FILES_DOWNLOAD_FINISH,
            &DownloadFinishParams {
                download_id: download_id.to_string(),
            },
        )
        .await
    }

    /// Cancel an open download session. Cancelling an unknown or already-closed
    /// session also succeeds without effect.
    pub async fn download_cancel(&self, download_id: &str) -> Result<OperationResult, ClientError> {
        self.request_typed(
            METHOD_FILES_DOWNLOAD_CANCEL,
            &DownloadCancelParams {
                download_id: download_id.to_string(),
            },
        )
        .await
    }

    /// Download one file in chunks and return its raw bytes with the
    /// revision metadata of the opened download session. A failed transfer
    /// cancels its server-side session.
    pub async fn download_bytes(
        &self,
        workspace_id: &str,
        path: &str,
    ) -> Result<FileBytes, ClientError> {
        let begin = self
            .download_begin(&DownloadBeginParams {
                workspace_id: workspace_id.to_string(),
                path: path.to_string(),
            })
            .await?;
        let chunk_size = u64::from(begin.chunk_size.max(1));
        let mut offset = 0u64;
        let mut bytes = Vec::new();
        loop {
            let length = if offset < begin.size {
                (begin.size - offset).min(chunk_size)
            } else {
                chunk_size
            };
            let chunk = match self
                .download_chunk(
                    &begin.download_id,
                    offset,
                    u32::try_from(length).unwrap_or(u32::MAX),
                )
                .await
            {
                Ok(chunk) => chunk,
                Err(error) => {
                    let _ = self.download_cancel(&begin.download_id).await;
                    return Err(error);
                }
            };
            let data = match decode_download_chunk(&chunk) {
                Ok(data) => data,
                Err(error) => {
                    let _ = self.download_cancel(&begin.download_id).await;
                    return Err(error);
                }
            };
            let received = data.len() as u64;
            bytes.extend_from_slice(&data);
            offset = offset.saturating_add(received);
            if chunk.eof || received == 0 {
                break;
            }
        }
        self.download_finish(&begin.download_id).await?;
        Ok(FileBytes {
            workspace_id: begin.workspace_id,
            path: begin.path,
            etag: begin.etag,
            mtime: begin.mtime,
            size: begin.size,
            data: encode_file_bytes(&bytes),
        })
    }

    /// Continue an open download session using `partial`, the contiguous
    /// prefix already received from offset 0, then finish the session and
    /// return the complete raw file bytes. The pinned revision's `etag` and
    /// `mtime` are not part of [`DownloadStatusResult`]; callers that need
    /// them must keep the result of their earlier [`Self::download_begin`]
    /// call. Unlike [`Self::download_bytes`], errors leave the session open
    /// so a later call can resume again.
    pub async fn resume_download(
        &self,
        download_id: &str,
        partial: &[u8],
    ) -> Result<ResumedDownload, ClientError> {
        self.resume_download_with_progress(download_id, partial, |_, _| {})
            .await
    }

    /// Like [`Self::resume_download`], calling `progress(transferred, size)`
    /// after each received chunk that advances the transfer past `partial`,
    /// where `size` is the pinned download size from `files.download.status`.
    /// Validation failures and rejected chunks never invoke `progress`; errors
    /// keep the same session-open semantics as [`Self::resume_download`].
    pub async fn resume_download_with_progress<P>(
        &self,
        download_id: &str,
        partial: &[u8],
        mut progress: P,
    ) -> Result<ResumedDownload, ClientError>
    where
        P: FnMut(u64, u64),
    {
        let status = self.download_status(download_id).await?;
        let partial_len = partial.len() as u64;
        if partial_len > status.size {
            return Err(ClientError::Protocol(ProtocolError::new(
                ErrorCode::InvalidParams,
                format!(
                    "partial data has {partial_len} bytes, more than the pinned download size {}",
                    status.size
                ),
            )));
        }
        // `status.transferred` counts bytes returned by this session, not
        // the next file offset; `partial` determines where the missing range
        // starts.
        let chunk_size = u64::from(status.chunk_size.max(1));
        let mut bytes = Vec::new();
        bytes.extend_from_slice(partial);
        let mut offset = partial_len;
        while offset < status.size {
            let length = (status.size - offset).min(chunk_size);
            let chunk = self
                .download_chunk(
                    download_id,
                    offset,
                    u32::try_from(length).unwrap_or(u32::MAX),
                )
                .await?;
            if chunk.offset != offset {
                return Err(ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Internal,
                    format!(
                        "download chunk offset {} does not match requested offset {offset}",
                        chunk.offset
                    ),
                )));
            }
            let data = decode_download_chunk(&chunk)?;
            if data.is_empty() {
                return Err(ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Internal,
                    "server returned an empty download chunk before the pinned size",
                )));
            }
            let next_offset = offset.saturating_add(data.len() as u64);
            if next_offset > status.size {
                return Err(ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Internal,
                    "server returned more download bytes than the pinned size",
                )));
            }
            if chunk.eof && next_offset < status.size {
                return Err(ClientError::Protocol(ProtocolError::new(
                    ErrorCode::Internal,
                    "download chunk ended before the pinned size",
                )));
            }
            bytes.extend_from_slice(&data);
            offset = next_offset;
            progress(offset, status.size);
        }
        self.download_finish(download_id).await?;
        Ok(ResumedDownload {
            workspace_id: status.workspace_id,
            path: status.path,
            size: status.size,
            bytes,
        })
    }
}

fn decode_download_chunk(chunk: &FileChunk) -> Result<Vec<u8>, ClientError> {
    decode_file_bytes(&chunk.data).map_err(ClientError::Protocol)
}
