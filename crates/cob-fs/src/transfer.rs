//! Streaming raw-byte transfers: chunked uploads staged outside the workspace
//! and range downloads checked against an immutable file revision.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cob_fsops::{FsOps, WriteDecision};
use sha1::{Digest, Sha1};

use crate::{FsError, LocalFs, WriteResult, clear_readonly, to_secs};

/// One chunk returned by [`FileDownload::read_chunk`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadChunk {
    pub offset: u64,
    pub bytes: Vec<u8>,
    pub eof: bool,
}

/// An opened download revision. The file is not held open between chunks:
/// each chunk rechecks the path and metadata against this revision and
/// reports a conflict if the file changed.
#[derive(Clone)]
pub struct FileDownload {
    fs: LocalFs,
    path: String,
    abs: PathBuf,
    size: u64,
    mtime: u64,
    modified: Option<SystemTime>,
    etag: String,
}

impl FileDownload {
    pub fn verify_revision(&self) -> Result<(), FsError> {
        let fresh = self.fs.open_download(&self.path)?;
        if fresh.abs != self.abs || fresh.modified != self.modified || fresh.etag != self.etag {
            return Err(FsError::Conflict {
                current_etag: fresh.etag,
                mtime: fresh.mtime,
                size: fresh.size,
            });
        }
        Ok(())
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn mtime(&self) -> u64 {
        self.mtime
    }

    pub fn etag(&self) -> &str {
        &self.etag
    }

    /// Read up to `length` raw bytes starting at `offset`.
    pub fn read_chunk(&self, offset: u64, length: usize) -> Result<DownloadChunk, FsError> {
        if offset > self.size {
            return Err(FsError::BadPath(self.path.clone()));
        }
        let (_, current) = self.fs.resolve_read(&self.path)?;
        let metadata = fs::metadata(&self.abs)?;
        if metadata.is_dir() {
            return Err(FsError::IsDirectory(self.path.clone()));
        }
        let modified = metadata.modified().ok();
        if current != self.abs || metadata.len() != self.size || modified != self.modified {
            let fresh = streaming_revision(&self.fs, &self.path)?;
            return Err(FsError::Conflict {
                current_etag: fresh.etag,
                mtime: fresh.mtime,
                size: fresh.size,
            });
        }
        let mut file = File::open(&self.abs)?;
        if offset > 0 {
            file.seek(SeekFrom::Start(offset))?;
        }
        let remaining = (self.size - offset).min(length as u64) as usize;
        let mut bytes = Vec::with_capacity(remaining);
        file.take(length as u64).read_to_end(&mut bytes)?;
        let eof = offset.saturating_add(bytes.len() as u64) >= self.size;
        Ok(DownloadChunk { offset, bytes, eof })
    }
}

/// A staged upload. Chunks are appended to a temporary file outside the
/// workspace; [`Self::finish`] copies the staged bytes into a sibling temp
/// file and renames it over the target atomically, so the workspace never
/// contains a partial target.
pub struct FileUpload {
    fs: LocalFs,
    path: String,
    target: PathBuf,
    /// Staged temp file in the system temp directory; `None` once finish
    /// consumed it. Dropping the value removes any leftover temp file.
    temp: Option<PathBuf>,
    file: Option<File>,
    expected_etag: Option<String>,
    force: bool,
    declared_size: Option<u64>,
    received: u64,
    hasher: Sha1,
    newlines: u64,
}

impl FileUpload {
    /// Switch a fresh upload to a server-owned staging file. Rebuild the
    /// streaming digest from the last acknowledged prefix after a restart.
    pub fn use_staging_file(
        &mut self,
        path: &Path,
        resume: Option<(u64, &str)>,
    ) -> Result<(), FsError> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(resume.is_none())
            .open(path)?;
        if let Some((len, digest)) = resume {
            if file.metadata()?.len() < len || self.declared_size.is_some_and(|size| len > size) {
                return Err(FsError::Io("invalid staged length".into()));
            }
            let mut reader = (&mut file).take(len);
            let mut buf = [0; 65536];
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                self.hasher.update(&buf[..n]);
                self.newlines += buf[..n].iter().filter(|b| **b == b'\n').count() as u64;
                self.received += n as u64;
            }
            if self.received != len || self.staged_digest() != digest {
                return Err(FsError::Io("invalid staged content".into()));
            }
            file.set_len(len)?;
        }
        self.file = Some(file);
        if let Some(old) = self.temp.replace(path.to_owned()) {
            let _ = fs::remove_file(old);
        }
        Ok(())
    }

    pub fn staged_digest(&self) -> String {
        self.hasher
            .clone()
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub fn sync_staged(&self) -> std::io::Result<()> {
        self.file.as_ref().unwrap().sync_data()
    }

    pub fn preserve_staging_file(&mut self) {
        self.temp.take();
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn received(&self) -> u64 {
        self.received
    }

    pub fn declared_size(&self) -> Option<u64> {
        self.declared_size
    }

    /// Append one in-order chunk and return the new received byte count.
    pub fn append(&mut self, bytes: &[u8]) -> Result<u64, FsError> {
        let new_total = self
            .received
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| FsError::TooLarge(self.path.clone()))?;
        if let Some(declared) = self.declared_size
            && new_total > declared
        {
            return Err(FsError::TooLarge(self.path.clone()));
        }
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| FsError::Io("upload session is already finished".to_string()))?;
        file.write_all(bytes)?;
        self.hasher.update(bytes);
        self.newlines += bytes.iter().filter(|byte| **byte == b'\n').count() as u64;
        self.received = new_total;
        Ok(self.received)
    }

    /// Return true when `bytes` exactly match the staged bytes already
    /// received at `offset`, allowing a transport retry of an accepted chunk
    /// to be treated as a no-op. Ranges beyond `received` return false.
    pub fn matches_received(&self, offset: u64, bytes: &[u8]) -> Result<bool, FsError> {
        let Some(end) = offset.checked_add(bytes.len() as u64) else {
            return Ok(false);
        };
        if end > self.received {
            return Ok(false);
        }
        let Some(temp) = self.temp.as_ref() else {
            return Ok(false);
        };
        let mut file = File::open(temp)?;
        if offset > 0 {
            file.seek(SeekFrom::Start(offset))?;
        }
        let mut existing = vec![0u8; bytes.len()];
        file.read_exact(&mut existing)?;
        Ok(existing == bytes)
    }

    /// Atomically replace the target with the staged bytes. Any failure leaves
    /// the original file untouched and removes the staged temp file.
    pub fn finish(mut self) -> Result<WriteResult, FsError> {
        let staged = self
            .temp
            .clone()
            .ok_or_else(|| FsError::Io("upload session is already finished".to_string()))?;
        let file = self
            .file
            .take()
            .ok_or_else(|| FsError::Io("upload session is already finished".to_string()))?;
        file.sync_all()?;
        drop(file);

        let existing = fs::symlink_metadata(&self.target).ok();
        if let Some(metadata) = existing.as_ref()
            && metadata.is_dir()
        {
            return Err(FsError::IsDirectory(self.path.clone()));
        }
        let current = match existing.as_ref() {
            Some(metadata) => Some(hash_path(&self.target, metadata)?),
            None => None,
        };
        match self.fs.evaluate_write(
            self.expected_etag.as_deref(),
            self.force,
            current
                .as_ref()
                .map(|(etag, mtime, size)| (etag.as_str(), *mtime, *size)),
        ) {
            WriteDecision::Proceed => {}
            WriteDecision::Missing => return Err(FsError::NotFound(self.path.clone())),
            WriteDecision::Conflict {
                current_etag,
                mtime,
                size,
            } => {
                return Err(FsError::Conflict {
                    current_etag,
                    mtime,
                    size,
                });
            }
        }

        let parent = self
            .target
            .parent()
            .ok_or_else(|| FsError::BadPath(self.path.clone()))?;
        let sibling = parent.join(self.fs.temp_file_name("tmp"));
        let result = (|| -> Result<(), FsError> {
            let mut source = File::open(&staged)?;
            let mut destination = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&sibling)?;
            std::io::copy(&mut source, &mut destination)?;
            destination.sync_all()?;
            drop(destination);
            if let Some(metadata) = existing.as_ref() {
                let _ = fs::set_permissions(&sibling, metadata.permissions());
            }
            fs::rename(&sibling, &self.target)?;
            Ok(())
        })();
        if let Err(error) = result {
            clear_readonly(&sibling);
            let _ = fs::remove_file(&sibling);
            return Err(error);
        }

        let metadata = fs::metadata(&self.target)?;
        let mtime = metadata.modified().ok().and_then(to_secs).unwrap_or(0);
        let digest = self.hasher.clone().finalize();
        let etag = digest_etag(mtime, self.received, &digest);
        let escaped = self.temp.take();
        if let Some(temp) = escaped {
            clear_readonly(&temp);
            let _ = fs::remove_file(temp);
        }
        Ok(WriteResult {
            etag,
            mtime,
            size: self.received,
            line_count: usize::try_from(self.newlines + 1).unwrap_or(usize::MAX),
        })
    }
}

impl Drop for FileUpload {
    fn drop(&mut self) {
        self.file.take();
        if let Some(temp) = self.temp.take() {
            clear_readonly(&temp);
            let _ = fs::remove_file(temp);
        }
    }
}

impl LocalFs {
    /// Open a stable revision for range downloads.
    pub fn open_download(&self, relative: &str) -> Result<FileDownload, FsError> {
        streaming_revision(self, relative)
    }

    /// Start a chunked raw-byte upload to `relative`.
    pub fn start_upload(
        &self,
        relative: &str,
        expected_etag: Option<&str>,
        force: bool,
        declared_size: Option<u64>,
    ) -> Result<FileUpload, FsError> {
        let (path, target) = self.resolve_parent(relative)?;
        let existing = fs::symlink_metadata(&target).ok();
        if let Some(metadata) = existing.as_ref()
            && metadata.is_dir()
        {
            return Err(FsError::IsDirectory(path));
        }
        if expected_etag.is_some() && !force {
            let current = match existing.as_ref() {
                Some(metadata) => Some(hash_path(&target, metadata)?),
                None => None,
            };
            match self.evaluate_write(
                expected_etag,
                force,
                current
                    .as_ref()
                    .map(|(etag, mtime, size)| (etag.as_str(), *mtime, *size)),
            ) {
                WriteDecision::Proceed => {}
                WriteDecision::Missing => return Err(FsError::NotFound(path)),
                WriteDecision::Conflict {
                    current_etag,
                    mtime,
                    size,
                } => {
                    return Err(FsError::Conflict {
                        current_etag,
                        mtime,
                        size,
                    });
                }
            }
        }
        let temp = std::env::temp_dir().join(self.temp_file_name("upl"));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        Ok(FileUpload {
            fs: self.clone(),
            path,
            target,
            temp: Some(temp),
            file: Some(file),
            expected_etag: expected_etag.map(str::to_string),
            force,
            declared_size,
            received: 0,
            hasher: Sha1::new(),
            newlines: 0,
        })
    }
}

fn streaming_revision(fs: &LocalFs, relative: &str) -> Result<FileDownload, FsError> {
    let (path, abs) = fs.resolve_read(relative)?;
    let metadata = fs::metadata(&abs)?;
    if metadata.is_dir() {
        return Err(FsError::IsDirectory(path));
    }
    let mut file = File::open(&abs)?;
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let mtime = metadata.modified().ok().and_then(to_secs).unwrap_or(0);
    let etag = digest_etag(mtime, metadata.len(), &hasher.finalize());
    Ok(FileDownload {
        fs: fs.clone(),
        path,
        abs,
        size: metadata.len(),
        mtime,
        modified: metadata.modified().ok(),
        etag,
    })
}

fn hash_path(target: &Path, metadata: &fs::Metadata) -> Result<(String, u64, u64), FsError> {
    let mut file = File::open(target)?;
    let mut hasher = Sha1::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let mtime = metadata.modified().ok().and_then(to_secs).unwrap_or(0);
    let len = metadata.len();
    Ok((digest_etag(mtime, len, &hasher.finalize()), mtime, len))
}

fn digest_etag(mtime: u64, len: u64, digest: &[u8]) -> String {
    let hash: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{mtime}-{len}-{}", &hash[..12])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cobdeck-transfer-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn chunked_upload_appends_in_order_and_replaces_atomically() {
        let root = temp_dir("upload");
        let fs_api = LocalFs::new(&root).unwrap();
        let mut upload = fs_api
            .start_upload("data.bin", None, false, Some(11))
            .unwrap();
        assert_eq!(upload.append(b"hello").unwrap(), 5);
        assert_eq!(upload.append(b"\nworld").unwrap(), 11);
        let too_large = upload.append(b"!").unwrap_err();
        assert!(matches!(too_large, FsError::TooLarge(_)));
        let written = upload.finish().unwrap();
        assert_eq!(written.size, 11);
        assert_eq!(written.line_count, 2);
        assert_eq!(fs::read(root.join("data.bin")).unwrap(), b"hello\nworld");
    }

    #[test]
    fn upload_matches_already_received_ranges() {
        let root = temp_dir("matches");
        let fs_api = LocalFs::new(&root).unwrap();
        let mut upload = fs_api
            .start_upload("data.bin", None, false, Some(10))
            .unwrap();
        assert_eq!(upload.append(b"hello").unwrap(), 5);
        assert!(upload.matches_received(0, b"hello").unwrap());
        assert!(upload.matches_received(0, b"he").unwrap());
        assert!(upload.matches_received(1, b"ell").unwrap());
        assert!(upload.matches_received(5, b"").unwrap());
        assert!(!upload.matches_received(0, b"world").unwrap());
        assert!(!upload.matches_received(3, b"world").unwrap());
        assert!(!upload.matches_received(0, b"hello!").unwrap());
        assert!(!upload.matches_received(6, b"").unwrap());
    }

    #[test]
    fn upload_and_download_round_trip_and_conflict_on_change() {
        let root = temp_dir("roundtrip");
        let fs_api = LocalFs::new(&root).unwrap();
        let bytes: Vec<u8> = (0..10_000u32).map(|value| (value % 251) as u8).collect();
        let mut upload = fs_api
            .start_upload("blob.bin", None, false, Some(bytes.len() as u64))
            .unwrap();
        for chunk in bytes.chunks(1024) {
            upload.append(chunk).unwrap();
        }
        let written = upload.finish().unwrap();
        assert_eq!(written.size, bytes.len() as u64);
        assert_eq!(fs::read(root.join("blob.bin")).unwrap(), bytes);

        let download = fs_api.open_download("blob.bin").unwrap();
        assert_eq!(download.etag(), written.etag);
        assert_eq!(download.size(), bytes.len() as u64);
        let mut collected = Vec::new();
        let mut offset = 0;
        loop {
            let chunk = download.read_chunk(offset, 3000).unwrap();
            collected.extend_from_slice(&chunk.bytes);
            offset += chunk.bytes.len() as u64;
            if chunk.eof {
                break;
            }
        }
        assert_eq!(collected, bytes);

        // Changing the file invalidates the opened revision.
        fs::write(root.join("blob.bin"), b"changed").unwrap();
        let error = download.read_chunk(0, 10).unwrap_err();
        assert!(matches!(error, FsError::Conflict { .. }));
    }

    #[test]
    fn upload_rejects_stale_etag_and_cancel_removes_temp() {
        let root = temp_dir("conflict");
        let fs_api = LocalFs::new(&root).unwrap();
        fs::write(root.join("a.txt"), b"old").unwrap();
        let old_etag = fs_api.open_download("a.txt").unwrap().etag().to_string();

        let error = match fs_api.start_upload("a.txt", Some("stale"), false, None) {
            Ok(_) => panic!("a stale etag must be rejected"),
            Err(error) => error,
        };
        assert!(matches!(error, FsError::Conflict { .. }));

        let mut upload = fs_api
            .start_upload("a.txt", Some(&old_etag), false, None)
            .unwrap();
        upload.append(b"new").unwrap();
        let temp = upload.temp.clone().unwrap();
        assert!(temp.exists());
        drop(upload);
        assert!(!temp.exists());
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"old");
    }

    #[test]
    fn upload_temp_lives_outside_the_workspace() {
        let root = temp_dir("outside");
        let fs_api = LocalFs::new(&root).unwrap();
        let upload = fs_api.start_upload("new.bin", None, false, None).unwrap();
        let temp = upload.temp.clone().unwrap();
        assert!(!temp.starts_with(&root));
        drop(upload);
    }
}
