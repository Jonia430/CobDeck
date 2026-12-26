//! Private to the exclusively locked server session directory.
use super::*;
use cob_server_protocol::ErrorCode;
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

#[derive(Serialize, Deserialize)]
enum Record {
    Upload {
        root: PathBuf,
        params: UploadBeginParams,
        received: u64,
        digest: String,
    },
    Download {
        root: PathBuf,
        params: DownloadBeginParams,
        etag: String,
        transferred: u64,
    },
}

fn storage(error: io::Error) -> CoreError {
    CoreError::new(ErrorCode::Internal, format!("transfer checkpoint: {error}"))
}

impl Drop for Transfers {
    fn drop(&mut self) {
        if self.dir.is_some() {
            for session in self.uploads.values_mut() {
                session.upload.preserve_staging_file();
            }
        }
    }
}

impl Transfers {
    pub(super) fn forget(&self, id: &str) {
        if let Some(dir) = &self.dir {
            if let Err(e) = fs::remove_file(dir.join(format!("{id}.json"))) {
                log::warn!("remove transfer checkpoint: {e}");
            }
        }
    }

    fn save_record(dir: &Path, id: &str, record: Record) -> Result<(), CoreError> {
        let bytes = serde_json::to_vec(&record).map_err(|e| storage(e.into()))?;
        cob_persist::write_atomic(&dir.join(format!("{id}.json")), &bytes).map_err(storage)
    }

    pub(crate) fn stage(&self, id: &str, session: &mut UploadSession) -> Result<(), CoreError> {
        if let Some(dir) = &self.dir {
            session
                .upload
                .use_staging_file(&dir.join(format!("{id}.part")), None)
                .map_err(CoreError::from_fs)?;
        }
        Ok(())
    }

    pub(crate) fn save(&self, id: &str) -> Result<(), CoreError> {
        let Some(dir) = &self.dir else { return Ok(()) };
        let record = if let Some(s) = self.uploads.get(id) {
            s.upload.sync_staged().map_err(storage)?;
            Record::Upload {
                root: s.root.clone(),
                params: s.params.clone(),
                received: s.upload.received(),
                digest: s.upload.staged_digest(),
            }
        } else {
            let s = &self.downloads[id];
            Record::Download {
                root: s.root.clone(),
                params: DownloadBeginParams {
                    workspace_id: s.workspace_id.clone(),
                    path: s.path().into(),
                },
                etag: s.download.etag().into(),
                transferred: s.transferred,
            }
        };
        Self::save_record(dir, id, record)
    }

    pub(crate) fn restore(
        &mut self,
        dir: PathBuf,
        timeout: Duration,
        roots: &HashMap<String, LocalFs>,
    ) -> io::Result<()> {
        fs::create_dir_all(&dir)?;
        self.dir = Some(dir.clone());
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_file() {
                continue;
            }
            if path.extension().is_some_and(|ext| ext == "tmp") {
                let _ = fs::remove_file(path);
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let id = path.file_stem().unwrap().to_string_lossy();
            let age = entry.metadata()?.modified()?.elapsed().unwrap_or_default();
            let restored = age < timeout
                && !self.is_full()
                && serde_json::from_slice(&fs::read(&path)?)
                    .ok()
                    .and_then(|record| self.resume(&id, record, roots, age))
                    .is_some();
            if !restored {
                fs::remove_file(path)?;
            }
        }
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "part")
                && !path.with_extension("json").exists()
            {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    fn resume(
        &mut self,
        id: &str,
        record: Record,
        roots: &HashMap<String, LocalFs>,
        age: Duration,
    ) -> Option<()> {
        let last_used = Instant::now().checked_sub(age)?;
        match record {
            Record::Upload {
                root,
                params,
                received,
                digest,
            } => {
                let ws = params.workspace_id.clone();
                let fs = roots.get(&ws)?;
                let part = self.dir.as_ref()?.join(format!("{id}.part"));
                if !id.starts_with("upload-")
                    || fs.root() != root
                    || received > MAX_UPLOAD_BYTES
                    || !part.symlink_metadata().ok()?.is_file()
                {
                    return None;
                }
                let (mut session, _) = begin_upload(id.into(), &ws, fs, params).ok()?;
                session
                    .upload
                    .use_staging_file(&part, Some((received, &digest)))
                    .ok()?;
                session.last_used = last_used;
                self.insert_upload(id.into(), session);
            }
            Record::Download {
                root,
                params,
                etag,
                transferred,
            } => {
                let ws = params.workspace_id.clone();
                let fs = roots.get(&ws)?;
                if !id.starts_with("download-") || fs.root() != root {
                    return None;
                }
                let (mut session, result) = begin_download(id.into(), &ws, fs, params).ok()?;
                if result.etag != etag {
                    return None;
                }
                session.transferred = transferred;
                session.last_used = last_used;
                self.insert_download(id.into(), session);
            }
        }
        Some(())
    }
}
