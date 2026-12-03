//! One workspace file backend: the local `cob-fs` reader or the SFTP
//! `cob-remote` reader.
//!
//! `LocalFs` is synchronous and `RemoteFs` runs on the Tokio runtime, so a
//! caller receives an [`FsReply`]: a finished local result or a channel that
//! delivers the remote one later. This keeps one copy of the file logic in the
//! shell instead of a local and a remote branch at every call site.
//!
//! Remote reads/writes always run off the UI thread. A local read stays
//! synchronous because opening a file is short, while a local save is only
//! worth moving to a worker once the editor flow is ready for it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_channel::Receiver;
use cob_fs::{
    Entry, EntryKind, FileContent, FindHit, FsError, LineEnding, Listing, LocalFs, TextEncoding,
    WriteResult,
};
use cob_remote::{RemoteEntry, RemoteFs, RemoteFsError, RemoteKind, RemoteListing, RemoteStat};
use cob_search::SearchOptions;
use cob_search::plan::{ParseCaps, SearchMode, SearchPlan};
use cob_ssh::SshControl;

use crate::runtime;

/// A result a synchronous backend can return immediately and an asynchronous
/// one delivers through a channel.
pub(crate) enum FsReply<T> {
    Ready(Result<T, FsError>),
    Pending(Receiver<Result<T, FsError>>),
}

impl<T> FsReply<T> {
    /// Await either kind, so a caller is written once for both backends.
    pub(crate) async fn resolve(self) -> Result<T, FsError> {
        match self {
            Self::Ready(result) => result,
            Self::Pending(receiver) => receiver.recv().await.unwrap_or_else(|_| {
                Err(FsError::Io(
                    "the file operation ended without a result".to_string(),
                ))
            }),
        }
    }
}

#[derive(Clone)]
pub(crate) enum Backend {
    Local(LocalFs),
    Remote(RemoteFs),
}

impl Backend {
    pub(crate) fn local(root: &Path) -> Result<Self, FsError> {
        LocalFs::new(root).map(Self::Local)
    }

    /// Resolve a remote workspace root over SFTP. Fails when the root is not
    /// an absolute directory on the server.
    pub(crate) async fn connect_remote(control: SshControl, root: String) -> anyhow::Result<Self> {
        RemoteFs::connect(control, root).await.map(Self::Remote)
    }

    pub(crate) fn is_remote(&self) -> bool {
        matches!(self, Self::Remote(_))
    }

    /// The remote filesystem when this backend drives one. Callers that need
    /// containment must branch on [`Self::is_remote`] first: a remote root is
    /// not a local path.
    pub(crate) fn remote(&self) -> Option<&RemoteFs> {
        match self {
            Self::Local(_) => None,
            Self::Remote(fs) => Some(fs),
        }
    }

    pub(crate) fn list(&self, path: &str, show_hidden: bool) -> FsReply<Listing> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.list(path, show_hidden)),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move {
                    fs.list(&path, show_hidden)
                        .await
                        .map(|listing| listing_from_remote(fs.root(), listing))
                        .map_err(map_remote_error)
                })
            }
        }
    }

    pub(crate) fn read_file(&self, path: &str) -> FsReply<FileContent> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.read_file(path)),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move {
                    fs.read_file(&path)
                        .await
                        .map(|file| content_from_remote(fs.root(), file))
                        .map_err(map_remote_error)
                })
            }
        }
    }

    pub(crate) fn write_file_encoded(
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
                            // SFTP does not return a modified time; the editor
                            // keeps the size it sent and refreshes on reload.
                            mtime: 0,
                            size: text.len() as u64,
                            line_count: text.lines().count().max(1),
                        })
                        .map_err(map_remote_error)
                })
            }
        }
    }

    pub(crate) fn stat(&self, path: &str) -> FsReply<Entry> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.stat(path)),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move {
                    fs.stat(&path)
                        .await
                        .map(|stat| entry_from_remote_stat(fs.root(), stat))
                        .map_err(map_remote_error)
                })
            }
        }
    }

    /// File-name matches for the SEARCH panel. The remote backend compiles the
    /// same `find` pipeline the command palette uses.
    pub(crate) fn find_names(
        &self,
        query: &str,
        limit: usize,
        timeout: Duration,
    ) -> FsReply<Vec<FindHit>> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.find_with_timeout(query, limit, timeout)),
            Self::Remote(fs) => {
                let remote = fs.clone();
                let query = query.to_string();
                let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
                pending(async move {
                    let options = SearchOptions {
                        limit: 0,
                        timeout_ms,
                        ..SearchOptions::default()
                    };
                    let plan = SearchPlan::new(options, SearchMode::Matches { limit });
                    let command =
                        plan.remote_command(remote.root(), &query, cob_session::posix_quote);
                    let output = remote
                        .control()
                        .exec(&command, timeout, 1024 * 1024)
                        .await
                        .map_err(|error| FsError::Io(format!("{error:#}")))?;
                    let parsed = plan
                        .parse_remote(&output.stdout_text(), &query, ParseCaps::default())
                        .ok_or_else(|| {
                            let stderr = output.stderr_text();
                            FsError::Io(if stderr.trim().is_empty() {
                                "remote search failed".to_string()
                            } else {
                                stderr.trim().to_string()
                            })
                        })?;
                    Ok(parsed
                        .files
                        .into_iter()
                        .map(|hit| FindHit {
                            path: hit.path,
                            name: hit.name,
                            kind: EntryKind::File,
                            score: 0,
                        })
                        .collect())
                })
            }
        }
    }
}

/// Run one remote future on the SSH runtime and return its channel.
fn pending<T, F>(work: F) -> FsReply<T>
where
    T: Send + 'static,
    F: std::future::Future<Output = Result<T, FsError>> + Send + 'static,
{
    let (tx, rx) = async_channel::bounded(1);
    runtime::runtime().spawn(async move {
        let result = work.await;
        let _ = tx.send(result).await;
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
        RemoteFsError::Cancelled => FsError::Io("transfer cancelled".to_string()),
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

/// Absolute POSIX path for a workspace-relative remote entry. Only display
/// and the image cache name use it, so it keeps the server's slash form.
pub(crate) fn remote_abs_path(root: &str, relative: &str) -> String {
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

fn entry_from_remote_stat(root: &str, stat: RemoteStat) -> Entry {
    let name = stat
        .path
        .rsplit('/')
        .next()
        .unwrap_or(&stat.path)
        .to_string();
    Entry {
        name,
        abs_path: PathBuf::from(remote_abs_path(root, &stat.path)),
        path: stat.path,
        kind: entry_kind(stat.kind),
        size: stat.size,
        mtime: stat.mtime,
        has_children: false,
    }
}

/// `cob-fs` content from an SFTP read. The path stays workspace-relative and
/// `root` is `None` because remote content has no local canonical root: image
/// and Markdown containment must not treat a server path as a local file.
pub(crate) fn content_from_remote(root: &str, file: cob_remote::RemoteFile) -> FileContent {
    let language = cob_fs::language_for(
        Path::new(&file.path)
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or(""),
    )
    .to_string();
    FileContent {
        abs_path: PathBuf::from(remote_abs_path(root, &file.path)),
        root: None,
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
