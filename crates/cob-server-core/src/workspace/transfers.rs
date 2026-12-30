//! Transfer RPCs, progress publication and expiry for workspace uploads and downloads.

use super::{Core, parse_params, to_value};
use crate::error::CoreError;
use crate::transfer;
use cob_server_protocol::{
    DownloadBeginParams, DownloadCancelParams, DownloadChunkParams, DownloadEventState,
    DownloadFinishParams, DownloadProgressEvent, DownloadStatusParams, ErrorCode, OperationResult,
    ProtocolError, TOPIC_FILES_DOWNLOAD_PROGRESS, TOPIC_FILES_UPLOAD_PROGRESS, UploadBeginParams,
    UploadCancelParams, UploadChunkParams, UploadEventState, UploadFinishParams,
    UploadProgressEvent, UploadStatusParams,
};
use serde::Serialize;
use serde_json::Value;
use std::time::Instant;

impl Core {
    pub(super) fn upload_begin(&self, params: UploadBeginParams) -> Result<Value, ProtocolError> {
        let workspace = self
            .workspace(&params.workspace_id)
            .map_err(ProtocolError::from)?;
        self.cleanup_expired_transfers();
        let mut transfers = self.lock_transfers();
        if transfers.is_full() {
            return Err(CoreError::new(ErrorCode::TooLarge, "too many open file transfers").into());
        }
        let upload_id = transfers.next_id("upload");
        let (mut session, result) =
            transfer::begin_upload(upload_id.clone(), &workspace.id, &workspace.fs, params)
                .map_err(ProtocolError::from)?;
        transfers.stage(&upload_id, &mut session)?;
        let event = UploadProgressEvent {
            workspace_id: workspace.id.clone(),
            upload_id: result.upload_id.clone(),
            path: result.path.clone(),
            state: UploadEventState::Started,
            received: 0,
            size: result.size,
        };
        transfers.insert_upload(upload_id.clone(), session);
        if let Err(error) = transfers.save(&upload_id) {
            transfers.take_upload(&upload_id);
            return Err(error.into());
        }
        drop(transfers);
        self.publish_upload_event(&event);
        to_value(&result)
    }

    pub(super) fn upload_chunk(&self, params: &Value) -> Result<Value, ProtocolError> {
        let params: UploadChunkParams = parse_params(params)?;
        self.cleanup_expired_transfers();
        let (event, result) = {
            let mut transfers = self.lock_transfers();
            let Some(session) = transfers.upload_mut(&params.upload_id) else {
                return Err(not_found_transfer("upload", &params.upload_id).into());
            };
            let previous = session.upload.received();
            let result = transfer::upload_chunk(session, &params).map_err(ProtocolError::from)?;
            let now = Instant::now();
            let due = session.last_progress_event.is_none_or(|last| {
                now.saturating_duration_since(last) >= self.upload_progress_interval
            });
            let event = if result.received > previous && due {
                session.last_progress_event = Some(now);
                Some(UploadProgressEvent {
                    workspace_id: session.workspace_id.clone(),
                    upload_id: params.upload_id.clone(),
                    path: session.upload.path().to_string(),
                    state: UploadEventState::Progress,
                    received: result.received,
                    size: session.upload.declared_size(),
                })
            } else {
                None
            };
            transfers.save(&params.upload_id)?;
            (event, result)
        };
        if let Some(event) = event {
            self.publish_upload_event(&event);
        }
        to_value(&result)
    }

    pub(super) fn upload_status(&self, params: &Value) -> Result<Value, ProtocolError> {
        let params: UploadStatusParams = parse_params(params)?;
        self.cleanup_expired_transfers();
        let mut transfers = self.lock_transfers();
        let Some(session) = transfers.upload_mut(&params.upload_id) else {
            return Err(not_found_transfer("upload", &params.upload_id).into());
        };
        let result = transfer::upload_status(session, &params.upload_id);
        transfers.save(&params.upload_id)?;
        to_value(&result)
    }

    pub(super) fn upload_finish(&self, params: &Value) -> Result<Value, ProtocolError> {
        let params: UploadFinishParams = parse_params(params)?;
        self.cleanup_expired_transfers();
        let session = {
            let mut transfers = self.lock_transfers();
            let Some(open) = transfers.upload_mut(&params.upload_id) else {
                return Err(not_found_transfer("upload", &params.upload_id).into());
            };
            open.last_used = Instant::now();
            if let Some(declared) = open.upload.declared_size()
                && open.upload.received() != declared
            {
                let received = open.upload.received();
                // Keep the session open so the client can resume and finish.
                return Err(CoreError::invalid_params(format!(
                    "upload is incomplete: received {received} of {declared} bytes"
                ))
                .into());
            }
            transfers.take_upload(&params.upload_id)
        }
        .ok_or_else(|| not_found_transfer("upload", &params.upload_id))?;
        let workspace = self
            .workspace(&session.workspace_id)
            .map_err(ProtocolError::from)?;
        let result = transfer::finish_upload(session).map_err(ProtocolError::from)?;
        workspace.state.invalidate_git_status();
        workspace
            .fs
            .invalidate_search(std::slice::from_ref(&result.path));
        let event = UploadProgressEvent {
            workspace_id: result.workspace_id.clone(),
            upload_id: params.upload_id,
            path: result.path.clone(),
            state: UploadEventState::Completed,
            received: result.size,
            size: Some(result.size),
        };
        self.publish_upload_event(&event);
        to_value(&result)
    }

    pub(super) fn upload_cancel(&self, params: &Value) -> Result<Value, ProtocolError> {
        let params: UploadCancelParams = parse_params(params)?;
        self.cleanup_expired_transfers();
        let cancelled = {
            let mut transfers = self.lock_transfers();
            transfers.cancel_upload(&params.upload_id)
        };
        if let Some(session) = cancelled {
            let event = UploadProgressEvent {
                workspace_id: session.workspace_id.clone(),
                upload_id: params.upload_id,
                path: session.upload.path().to_string(),
                state: UploadEventState::Cancelled,
                received: session.upload.received(),
                size: session.upload.declared_size(),
            };
            // Drop the session (removing its staged temp file) before
            // publishing so listeners never observe a live session.
            drop(session);
            self.publish_upload_event(&event);
        }
        to_value(&OperationResult::ok())
    }

    /// Append one transfer progress event to the workspace log and broadcast
    /// it to live subscribers. Missing workspaces are ignored: closing a
    /// workspace discards its transfer sessions without publishing events.
    fn publish_transfer_event<T: Serialize>(&self, workspace_id: &str, topic: &str, event: &T) {
        let Ok(workspace) = self.workspace(workspace_id) else {
            return;
        };
        let events = workspace.state.append_events(vec![(
            topic.to_string(),
            serde_json::to_value(event).unwrap_or(Value::Null),
        )]);
        self.broadcast.publish(events);
    }

    fn publish_upload_event(&self, event: &UploadProgressEvent) {
        self.publish_transfer_event(&event.workspace_id, TOPIC_FILES_UPLOAD_PROGRESS, event);
    }

    fn publish_download_event(&self, event: &DownloadProgressEvent) {
        self.publish_transfer_event(&event.workspace_id, TOPIC_FILES_DOWNLOAD_PROGRESS, event);
    }

    pub(super) fn download_begin(
        &self,
        params: DownloadBeginParams,
    ) -> Result<Value, ProtocolError> {
        let workspace = self
            .workspace(&params.workspace_id)
            .map_err(ProtocolError::from)?;
        self.cleanup_expired_transfers();
        let mut transfers = self.lock_transfers();
        if transfers.is_full() {
            return Err(CoreError::new(ErrorCode::TooLarge, "too many open file transfers").into());
        }
        let download_id = transfers.next_id("download");
        let (session, result) =
            transfer::begin_download(download_id.clone(), &workspace.id, &workspace.fs, params)
                .map_err(ProtocolError::from)?;
        let event = DownloadProgressEvent {
            workspace_id: workspace.id.clone(),
            download_id: result.download_id.clone(),
            path: result.path.clone(),
            state: DownloadEventState::Started,
            transferred: 0,
            size: result.size,
        };
        transfers.insert_download(download_id.clone(), session);
        if let Err(error) = transfers.save(&download_id) {
            transfers.take_download(&download_id);
            return Err(error.into());
        }
        drop(transfers);
        self.publish_download_event(&event);
        to_value(&result)
    }

    pub(super) fn download_chunk(&self, params: &Value) -> Result<Value, ProtocolError> {
        let params: DownloadChunkParams = parse_params(params)?;
        self.cleanup_expired_transfers();
        let (event, result) = {
            let mut transfers = self.lock_transfers();
            let Some(session) = transfers.download_mut(&params.download_id) else {
                return Err(not_found_transfer("download", &params.download_id).into());
            };
            let previous = session.transferred();
            let result = transfer::download_chunk(session, &params).map_err(ProtocolError::from)?;
            let now = Instant::now();
            let due = session.last_progress_event.is_none_or(|last| {
                now.saturating_duration_since(last) >= self.download_progress_interval
            });
            let event = if session.transferred() > previous && due {
                session.last_progress_event = Some(now);
                Some(DownloadProgressEvent {
                    workspace_id: session.workspace_id.clone(),
                    download_id: params.download_id.clone(),
                    path: session.path().to_string(),
                    state: DownloadEventState::Progress,
                    transferred: session.transferred(),
                    size: session.size(),
                })
            } else {
                None
            };
            transfers.save(&params.download_id)?;
            (event, result)
        };
        if let Some(event) = event {
            self.publish_download_event(&event);
        }
        to_value(&result)
    }

    pub(super) fn download_status(&self, params: &Value) -> Result<Value, ProtocolError> {
        let params: DownloadStatusParams = parse_params(params)?;
        self.cleanup_expired_transfers();
        let mut transfers = self.lock_transfers();
        let Some(session) = transfers.download_mut(&params.download_id) else {
            return Err(not_found_transfer("download", &params.download_id).into());
        };
        let result = transfer::download_status(session, &params.download_id);
        transfers.save(&params.download_id)?;
        to_value(&result)
    }

    pub(super) fn download_finish(&self, params: &Value) -> Result<Value, ProtocolError> {
        let params: DownloadFinishParams = parse_params(params)?;
        self.cleanup_expired_transfers();
        let session = {
            let mut transfers = self.lock_transfers();
            if let Some(session) = transfers.download_mut(&params.download_id) {
                session.verify()?;
            }
            transfers.take_download(&params.download_id)
        }
        .ok_or_else(|| not_found_transfer("download", &params.download_id))?;
        let event = DownloadProgressEvent {
            workspace_id: session.workspace_id.clone(),
            download_id: params.download_id,
            path: session.path().to_string(),
            state: DownloadEventState::Completed,
            transferred: session.transferred(),
            size: session.size(),
        };
        drop(session);
        self.publish_download_event(&event);
        to_value(&OperationResult::ok())
    }

    pub(super) fn download_cancel(&self, params: &Value) -> Result<Value, ProtocolError> {
        let params: DownloadCancelParams = parse_params(params)?;
        self.cleanup_expired_transfers();
        let cancelled = {
            let mut transfers = self.lock_transfers();
            transfers.take_download(&params.download_id)
        };
        if let Some(session) = cancelled {
            let event = DownloadProgressEvent {
                workspace_id: session.workspace_id.clone(),
                download_id: params.download_id,
                path: session.path().to_string(),
                state: DownloadEventState::Cancelled,
                transferred: session.transferred(),
                size: session.size(),
            };
            drop(session);
            self.publish_download_event(&event);
        }
        to_value(&OperationResult::ok())
    }

    /// Discard idle transfer sessions and publish a `cancelled` event for each
    /// expired session whose workspace is still open. Sessions are removed
    /// under the transfers lock before events are published, so a session can
    /// emit at most one terminal event even when cleanup runs concurrently.
    pub(super) fn cleanup_expired_transfers(&self) {
        let expired = {
            let mut transfers = self.lock_transfers();
            transfers.cleanup_expired(Instant::now(), self.transfer_idle_timeout)
        };
        if expired.is_empty() {
            return;
        }
        let upload_events: Vec<UploadProgressEvent> = expired
            .uploads
            .into_iter()
            .map(|(upload_id, session)| UploadProgressEvent {
                workspace_id: session.workspace_id.clone(),
                upload_id,
                path: session.upload.path().to_string(),
                state: UploadEventState::Cancelled,
                received: session.upload.received(),
                size: session.upload.declared_size(),
            })
            .collect();
        let download_events: Vec<DownloadProgressEvent> = expired
            .downloads
            .into_iter()
            .map(|(download_id, session)| DownloadProgressEvent {
                workspace_id: session.workspace_id.clone(),
                download_id,
                path: session.path().to_string(),
                state: DownloadEventState::Cancelled,
                transferred: session.transferred(),
                size: session.size(),
            })
            .collect();
        for event in &upload_events {
            self.publish_upload_event(event);
        }
        for event in &download_events {
            self.publish_download_event(event);
        }
    }

    pub(super) fn lock_transfers(&self) -> std::sync::MutexGuard<'_, transfer::Transfers> {
        self.transfers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn not_found_transfer(kind: &str, id: &str) -> CoreError {
    CoreError::new(
        ErrorCode::NotFound,
        format!("{kind} session not found: {id}"),
    )
}
