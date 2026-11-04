//! One desktop-side entry point over the local and SFTP file backends.
//!
//! The backends keep their own I/O: `LocalFs` is synchronous, `RemoteFs` runs
//! on the tokio runtime. `FilesService` dispatches to the right one and
//! normalizes both results to `cob-fs` types, so a handler carries one copy of
//! the logic instead of a local and a remote branch. Local operations come
//! back as [`FsReply::Ready`]; remote ones as [`FsReply::Pending`].
//!
//! `cob-explorer` stays a pure model: it never sees this type or a future.

use std::future::Future;
use std::path::{Path, PathBuf};

use async_channel::Receiver;
use cob_fs::DeleteOutcome;
use cob_fs::{
    Entry, EntryKind, FileContent, FsError, LineEnding, Listing, LocalFs, TextEncoding, WriteResult,
};
use cob_remote::{RemoteEntry, RemoteFs, RemoteFsError, RemoteKind, RemoteListing};

use crate::runtime;

/// A result that a synchronous local backend can return immediately and an
/// asynchronous remote backend delivers through a channel.
pub(super) enum FsReply<T> {
    Ready(Result<T, FsError>),
    Pending(Receiver<Result<T, FsError>>),
}

/// A file read normalized across backends.
pub(super) struct ServiceFile {
    pub content: FileContent,
    /// Raw bytes for a remote image. The local viewer can re-read the file, but
    /// a remote image has to be written to the temp cache before GPUI decodes
    /// it, so the fetched bytes travel with the read.
    pub remote_bytes: Option<Vec<u8>>,
}

#[derive(Clone)]
pub(super) enum FilesService {
    Local(LocalFs),
    Remote(RemoteFs),
}

impl FilesService {
    pub(super) fn is_remote(&self) -> bool {
        matches!(self, Self::Remote(_))
    }

    pub(super) fn root_display(&self) -> String {
        match self {
            Self::Local(fs) => fs.root().display().to_string(),
            Self::Remote(fs) => fs.root().to_string(),
        }
    }

    /// Whether deleting through this backend can use the system trash.
    pub(super) fn can_recycle(&self) -> bool {
        match self {
            Self::Local(fs) => fs.can_recycle(),
            Self::Remote(_) => false,
        }
    }

    pub(super) fn list(&self, path: &str, show_hidden: bool) -> FsReply<Listing> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.list(path, show_hidden)),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move {
                    fs.list(&path, show_hidden)
                        .await
                        .map(|listing| listing_from_remote(fs.root(), listing))
                })
            }
        }
    }

    pub(super) fn read_file(&self, path: &str) -> FsReply<ServiceFile> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.read_file(path).map(|content| ServiceFile {
                content,
                remote_bytes: None,
            })),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move {
                    fs.read_file(&path).await.map(|file| {
                        let remote_bytes = file.image.then(|| file.bytes.clone());
                        ServiceFile {
                            content: content_from_remote(fs.root(), file),
                            remote_bytes,
                        }
                    })
                })
            }
        }
    }

    pub(super) fn write_file_encoded(
        &self,
        path: &str,
        text: &str,
        encoding: TextEncoding,
        eol: LineEnding,
        expected_etag: Option<&str>,
        force: bool,
    ) -> FsReply<WriteResult> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.write_file_encoded(
                path,
                text,
                encoding,
                eol,
                expected_etag,
                force,
            )),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                let text = text.to_string();
                let expected = expected_etag.map(str::to_string);
                pending(async move {
                    fs.write_file_encoded(&path, &text, encoding, eol, expected.as_deref(), force)
                        .await
                        .map(|etag| WriteResult {
                            etag,
                            // SFTP does not return a modified time; the editor keeps
                            // the size it sent and refreshes the rest on reload.
                            mtime: 0,
                            size: text.len() as u64,
                            line_count: text.lines().count().max(1),
                        })
                })
            }
        }
    }

    pub(super) fn create_file(&self, path: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.create_file(path).map(|_| ())),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move { fs.create_file(&path).await })
            }
        }
    }

    pub(super) fn create_dir(&self, path: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.create_dir(path).map(|_| ())),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move { fs.create_dir(&path).await })
            }
        }
    }

    pub(super) fn rename(&self, from: &str, to: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.rename(from, to)),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let from = from.to_string();
                let to = to.to_string();
                pending(async move { fs.rename(&from, &to).await })
            }
        }
    }

    /// Delete an entry. `to_trash` asks the local backend for the system
    /// trash; SFTP has no trash and always reports [`DeleteOutcome::Permanent`].
    pub(super) fn delete(
        &self,
        path: &str,
        recursive: bool,
        to_trash: bool,
    ) -> FsReply<DeleteOutcome> {
        match self {
            Self::Local(fs) => {
                // A delete can block on a slow or locked volume (the shell
                // moves the entry and confirms the trash result), so it runs on
                // a worker thread even though the rest of the local backend is
                // synchronous.
                let fs = fs.clone();
                let path = path.to_string();
                let (tx, rx) = async_channel::bounded(1);
                std::thread::spawn(move || {
                    let result = if to_trash && fs.can_recycle() {
                        fs.delete_to_trash(&path)
                    } else {
                        fs.delete(&path, recursive)
                            .map(|_| DeleteOutcome::Permanent)
                    };
                    let _ = tx.send_blocking(result);
                });
                FsReply::Pending(rx)
            }
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move {
                    fs.delete(&path, recursive)
                        .await
                        .map(|_| DeleteOutcome::Permanent)
                })
            }
        }
    }
}

fn pending<T: Send + 'static>(
    future: impl Future<Output = Result<T, RemoteFsError>> + Send + 'static,
) -> FsReply<T> {
    let (tx, rx) = async_channel::bounded(1);
    runtime::runtime().spawn(async move {
        let _ = tx.send(future.await.map_err(map_remote_error)).await;
    });
    FsReply::Pending(rx)
}

fn map_remote_error(error: RemoteFsError) -> FsError {
    match error {
        RemoteFsError::BadPath(path) => FsError::BadPath(path),
        RemoteFsError::NotFound(path) => FsError::NotFound(path),
        RemoteFsError::IsDirectory(path) => FsError::IsDirectory(path),
        RemoteFsError::TooLarge(path) => FsError::TooLarge(path),
        RemoteFsError::Exists(path) => FsError::Exists(path),
        RemoteFsError::Conflict {
            current_etag,
            mtime,
            size,
        } => FsError::Conflict {
            current_etag,
            mtime,
            size,
        },
        RemoteFsError::Sftp(message) => FsError::Io(message),
    }
}

fn entry_kind(kind: RemoteKind) -> EntryKind {
    match kind {
        RemoteKind::File => EntryKind::File,
        RemoteKind::Dir => EntryKind::Dir,
        RemoteKind::Symlink => EntryKind::Symlink,
        RemoteKind::Other => EntryKind::Other,
    }
}

/// Absolute POSIX path for a workspace-relative remote entry. The app only
/// displays it (and uses it for the image cache name), so it is kept in the
/// same slash form the remote shell reported.
fn remote_abs_path(root: &str, relative: &str) -> String {
    if relative.is_empty() {
        root.to_string()
    } else if root.ends_with('/') {
        format!("{root}{relative}")
    } else {
        format!("{root}/{relative}")
    }
}

fn listing_from_remote(root: &str, listing: RemoteListing) -> Listing {
    Listing {
        path: listing.path,
        abs_path: PathBuf::from(remote_abs_path(root, "")),
        entries: listing
            .entries
            .into_iter()
            .map(|entry| entry_from_remote_entry(root, entry))
            .collect(),
        truncated: listing.truncated,
    }
}

fn entry_from_remote_entry(root: &str, entry: RemoteEntry) -> Entry {
    Entry {
        name: entry.name,
        abs_path: PathBuf::from(remote_abs_path(root, &entry.path)),
        path: entry.path,
        kind: entry_kind(entry.kind),
        size: entry.size,
        mtime: entry.mtime,
        has_children: entry.has_children,
    }
}

fn content_from_remote(root: &str, file: cob_remote::RemoteFile) -> FileContent {
    let language = extension_of(&file.path);
    FileContent {
        abs_path: PathBuf::from(remote_abs_path(root, &file.path)),
        path: file.path,
        line_count: file.text.lines().count().max(1),
        text: file.text,
        etag: file.etag,
        mtime: file.mtime,
        size: file.size,
        language,
        binary: file.binary,
        image: file.image,
        truncated: file.truncated,
        encoding: file.encoding,
        eol: file.eol,
    }
}

fn extension_of(path: &str) -> String {
    cob_fs::language_for(
        Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or(""),
    )
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_paths_join_without_double_slashes() {
        assert_eq!(
            remote_abs_path("/home/u", "src/main.rs"),
            "/home/u/src/main.rs"
        );
        assert_eq!(remote_abs_path("/home/u/", "src"), "/home/u/src");
        assert_eq!(remote_abs_path("/", "etc"), "/etc");
        assert_eq!(remote_abs_path("/home/u", ""), "/home/u");
    }
}
