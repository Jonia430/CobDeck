//! Chunked upload and range-download sessions.
//!
//! Upload sessions stage bytes outside the workspace and replace the target
//! atomically on finish; download sessions pin a file revision so every chunk
//! is checked against the same size, mtime and etag.

mod store;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use cob_fs::{FileDownload, FileUpload, LocalFs};
use cob_server_protocol::{
    DownloadBeginParams, DownloadBeginResult, DownloadChunkParams, DownloadStatusResult, FileChunk,
    FileWriteResult, MAX_FILE_CHUNK_BYTES, MAX_UPLOAD_BYTES, UploadBeginParams, UploadBeginResult,
    UploadChunkParams, UploadProgress, UploadStatusResult, decode_file_bytes, encode_file_bytes,
};

use crate::error::CoreError;

/// Maximum number of upload and download sessions kept open at once.
pub(crate) const MAX_OPEN_TRANSFERS: usize = 32;
/// Idle time after which a transfer session is discarded (and its upload temp
/// file removed).
pub(crate) const TRANSFER_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

pub(crate) struct UploadSession {
    root: PathBuf,
    pub workspace_id: String,
    pub upload: FileUpload,
    params: UploadBeginParams,
    pub last_used: Instant,
    /// When the last `progress` event was published for this upload. `None`
    /// until the first advancing chunk emits one immediately.
    pub last_progress_event: Option<Instant>,
}

pub(crate) struct DownloadSession {
    root: PathBuf,
    pub workspace_id: String,
    download: FileDownload,
    pub last_used: Instant,
    /// When the last `progress` event was published for this download. `None`
    /// until the first advancing chunk emits one immediately.
    pub last_progress_event: Option<Instant>,
    /// Cumulative bytes returned by chunks of this session.
    transferred: u64,
}

impl DownloadSession {
    pub(crate) fn verify(&self) -> Result<(), CoreError> {
        self.download.verify_revision().map_err(CoreError::from_fs)
    }

    pub(crate) fn transferred(&self) -> u64 {
        self.transferred
    }

    pub(crate) fn path(&self) -> &str {
        self.download.path()
    }

    pub(crate) fn size(&self) -> u64 {
        self.download.size()
    }
}

#[derive(Default)]
pub(crate) struct Transfers {
    uploads: HashMap<String, UploadSession>,
    downloads: HashMap<String, DownloadSession>,
    next_id: u64,
    dir: Option<PathBuf>,
}

/// Upload and download sessions removed because they exceeded the idle timeout.
#[derive(Default)]
pub(crate) struct ExpiredTransfers {
    pub uploads: Vec<(String, UploadSession)>,
    pub downloads: Vec<(String, DownloadSession)>,
}

impl ExpiredTransfers {
    pub(crate) fn is_empty(&self) -> bool {
        self.uploads.is_empty() && self.downloads.is_empty()
    }
}

impl Transfers {
    pub(crate) fn is_empty(&self) -> bool {
        self.uploads.is_empty() && self.downloads.is_empty()
    }

    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Remove sessions idle for at least `idle_timeout` and return them so the
    /// caller can publish their cancellation events after releasing the lock.
    pub(crate) fn cleanup_expired(
        &mut self,
        now: Instant,
        idle_timeout: Duration,
    ) -> ExpiredTransfers {
        let mut expired = ExpiredTransfers::default();
        let uploads = std::mem::take(&mut self.uploads);
        for (id, session) in uploads {
            if now.saturating_duration_since(session.last_used) >= idle_timeout {
                expired.uploads.push((id, session));
            } else {
                self.uploads.insert(id, session);
            }
        }
        let downloads = std::mem::take(&mut self.downloads);
        for (id, session) in downloads {
            if now.saturating_duration_since(session.last_used) >= idle_timeout {
                expired.downloads.push((id, session));
            } else {
                self.downloads.insert(id, session);
            }
        }
        for (id, _) in &expired.uploads {
            self.forget(id);
        }
        for (id, _) in &expired.downloads {
            self.forget(id);
        }
        expired
    }

    pub(crate) fn remove_workspace(&mut self, workspace_id: &str) {
        for (id, session) in &self.uploads {
            if session.workspace_id == workspace_id {
                self.forget(id);
            }
        }
        for (id, session) in &self.downloads {
            if session.workspace_id == workspace_id {
                self.forget(id);
            }
        }
        self.uploads
            .retain(|_, session| session.workspace_id != workspace_id);
        self.downloads
            .retain(|_, session| session.workspace_id != workspace_id);
    }

    pub(crate) fn is_full(&self) -> bool {
        self.uploads.len() + self.downloads.len() >= MAX_OPEN_TRANSFERS
    }

    pub(crate) fn next_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        if self.dir.is_some() {
            let epoch = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            return format!("{prefix}-{}-{}", epoch.as_nanos(), self.next_id);
        }
        format!("{prefix}-{}", self.next_id)
    }

    pub(crate) fn insert_upload(&mut self, upload_id: String, session: UploadSession) {
        self.uploads.insert(upload_id, session);
    }

    pub(crate) fn upload_mut(&mut self, upload_id: &str) -> Option<&mut UploadSession> {
        self.uploads.get_mut(upload_id)
    }

    pub(crate) fn take_upload(&mut self, upload_id: &str) -> Option<UploadSession> {
        let session = self.uploads.remove(upload_id)?;
        self.forget(upload_id);
        Some(session)
    }

    pub(crate) fn cancel_upload(&mut self, upload_id: &str) -> Option<UploadSession> {
        let session = self.uploads.remove(upload_id)?;
        self.forget(upload_id);
        Some(session)
    }

    pub(crate) fn insert_download(&mut self, download_id: String, session: DownloadSession) {
        self.downloads.insert(download_id, session);
    }

    pub(crate) fn download_mut(&mut self, download_id: &str) -> Option<&mut DownloadSession> {
        self.downloads.get_mut(download_id)
    }

    pub(crate) fn take_download(&mut self, download_id: &str) -> Option<DownloadSession> {
        let session = self.downloads.remove(download_id)?;
        self.forget(download_id);
        Some(session)
    }
}

pub(crate) fn begin_upload(
    upload_id: String,
    workspace_id: &str,
    fs: &LocalFs,
    params: UploadBeginParams,
) -> Result<(UploadSession, UploadBeginResult), CoreError> {
    if let Some(size) = params.size
        && size > MAX_UPLOAD_BYTES
    {
        return Err(CoreError::new(
            cob_server_protocol::ErrorCode::TooLarge,
            format!("upload exceeds the {MAX_UPLOAD_BYTES}-byte limit"),
        ));
    }
    let upload = fs
        .start_upload(
            &params.path,
            params.expected_etag.as_deref(),
            params.force,
            params.size,
        )
        .map_err(CoreError::from_fs)?;
    let path = upload.path().to_string();
    let result = UploadBeginResult {
        upload_id,
        workspace_id: workspace_id.to_string(),
        path,
        chunk_size: MAX_FILE_CHUNK_BYTES as u32,
        size: params.size,
    };
    let session = UploadSession {
        root: fs.root().into(),
        workspace_id: workspace_id.to_string(),
        upload,
        params,
        last_used: Instant::now(),
        last_progress_event: None,
    };
    Ok((session, result))
}

pub(crate) fn upload_chunk(
    session: &mut UploadSession,
    params: &UploadChunkParams,
) -> Result<UploadProgress, CoreError> {
    let bytes = decode_file_bytes(&params.data)
        .map_err(|error| CoreError::new(error.code, error.message))?;
    if bytes.len() > MAX_FILE_CHUNK_BYTES {
        return Err(CoreError::new(
            cob_server_protocol::ErrorCode::TooLarge,
            format!("upload chunk exceeds {MAX_FILE_CHUNK_BYTES} bytes"),
        ));
    }
    let received = session.upload.received();
    if params.offset < received {
        // A transport retry of an already-accepted chunk is a no-op when the
        // resent bytes match what was staged; any other overlap is rejected.
        let within = params
            .offset
            .checked_add(bytes.len() as u64)
            .is_some_and(|end| end <= received);
        let matches = within
            && session
                .upload
                .matches_received(params.offset, &bytes)
                .map_err(CoreError::from_fs)?;
        if matches {
            session.last_used = Instant::now();
            return Ok(UploadProgress {
                upload_id: params.upload_id.clone(),
                received,
            });
        }
        return Err(CoreError::invalid_params(format!(
            "upload chunk at offset {} does not match received bytes (received {received})",
            params.offset
        )));
    }
    if params.offset != received {
        return Err(CoreError::invalid_params(format!(
            "upload chunk offset {} does not match received {received}",
            params.offset
        )));
    }
    let new_total = received
        .checked_add(bytes.len() as u64)
        .ok_or_else(|| CoreError::invalid_params("upload size overflow"))?;
    if new_total > MAX_UPLOAD_BYTES {
        return Err(CoreError::new(
            cob_server_protocol::ErrorCode::TooLarge,
            format!("upload exceeds the {MAX_UPLOAD_BYTES}-byte limit"),
        ));
    }
    let received = session.upload.append(&bytes).map_err(CoreError::from_fs)?;
    session.last_used = Instant::now();
    Ok(UploadProgress {
        upload_id: params.upload_id.clone(),
        received,
    })
}

pub(crate) fn upload_status(session: &mut UploadSession, upload_id: &str) -> UploadStatusResult {
    session.last_used = Instant::now();
    UploadStatusResult {
        upload_id: upload_id.to_string(),
        workspace_id: session.workspace_id.clone(),
        path: session.upload.path().to_string(),
        received: session.upload.received(),
        prefix_sha1: Some(session.upload.staged_digest()),
        chunk_size: MAX_FILE_CHUNK_BYTES as u32,
        size: session.upload.declared_size(),
    }
}

pub(crate) fn finish_upload(session: UploadSession) -> Result<FileWriteResult, CoreError> {
    if let Some(declared) = session.upload.declared_size()
        && session.upload.received() != declared
    {
        return Err(CoreError::invalid_params(format!(
            "upload is incomplete: received {} of {declared} bytes",
            session.upload.received()
        )));
    }
    let workspace_id = session.workspace_id;
    let path = session.upload.path().to_string();
    let written = session.upload.finish().map_err(CoreError::from_fs)?;
    Ok(FileWriteResult {
        workspace_id,
        path,
        etag: written.etag,
        mtime: written.mtime,
        size: written.size,
        line_count: written.line_count,
    })
}

pub(crate) fn begin_download(
    download_id: String,
    workspace_id: &str,
    fs: &LocalFs,
    params: DownloadBeginParams,
) -> Result<(DownloadSession, DownloadBeginResult), CoreError> {
    let download = fs.open_download(&params.path).map_err(CoreError::from_fs)?;
    let result = DownloadBeginResult {
        download_id,
        workspace_id: workspace_id.to_string(),
        path: params.path,
        size: download.size(),
        mtime: download.mtime(),
        etag: download.etag().to_string(),
        chunk_size: MAX_FILE_CHUNK_BYTES as u32,
    };
    let session = DownloadSession {
        root: fs.root().into(),
        workspace_id: workspace_id.to_string(),
        download,
        last_used: Instant::now(),
        last_progress_event: None,
        transferred: 0,
    };
    Ok((session, result))
}

pub(crate) fn download_status(
    session: &mut DownloadSession,
    download_id: &str,
) -> DownloadStatusResult {
    session.last_used = Instant::now();
    DownloadStatusResult {
        download_id: download_id.to_string(),
        workspace_id: session.workspace_id.clone(),
        path: session.path().to_string(),
        transferred: session.transferred(),
        size: session.size(),
        chunk_size: MAX_FILE_CHUNK_BYTES as u32,
    }
}

pub(crate) fn download_chunk(
    session: &mut DownloadSession,
    params: &DownloadChunkParams,
) -> Result<FileChunk, CoreError> {
    if params.length == 0 || params.length as usize > MAX_FILE_CHUNK_BYTES {
        return Err(CoreError::invalid_params(format!(
            "download chunk length must be between 1 and {MAX_FILE_CHUNK_BYTES}"
        )));
    }
    if params.offset > session.download.size() {
        return Err(CoreError::invalid_params(format!(
            "download offset {} is past the file size {}",
            params.offset,
            session.download.size()
        )));
    }
    let chunk = session
        .download
        .read_chunk(params.offset, params.length as usize)
        .map_err(CoreError::from_fs)?;
    session.last_used = Instant::now();
    session.transferred = session.transferred.saturating_add(chunk.bytes.len() as u64);
    Ok(FileChunk {
        download_id: params.download_id.clone(),
        offset: chunk.offset,
        data: encode_file_bytes(&chunk.bytes),
        eof: chunk.eof,
    })
}
