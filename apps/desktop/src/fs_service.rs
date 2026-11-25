//! One desktop-side entry point over the local and SFTP file backends.
//!
//! The backends keep their own I/O: `LocalFs` is synchronous, `RemoteFs` runs
//! on the tokio runtime. `FilesService` dispatches to the right one and
//! normalizes both results to `cob-fs` types, so a handler carries one copy of
//! the logic instead of a local and a remote branch. Local reads come back as
//! [`FsReply::Ready`]; a local write runs on a worker, because the write ends
//! with `fsync` on the UI thread's frame budget, and remote operations are
//! always [`FsReply::Pending`].
//!
//! `cob-explorer` stays a pure model: it never sees this type or a future.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::runtime;
use async_channel::Receiver;
use cob_fs::DeleteOutcome;
use cob_fs::{
    Entry, EntryKind, FileContent, FsError, LineEnding, Listing, LocalFs, TextEncoding,
    TrashPrompt, WriteResult,
};
use cob_remote::{RemoteEntry, RemoteFs, RemoteFsError, RemoteKind, RemoteListing};
use cob_search::SearchOptions;
use cob_search::plan::{ParseCaps, SearchMode, SearchPlan, parse_grep_lines};

/// A result that a synchronous local backend can return immediately and an
/// asynchronous remote backend delivers through a channel.
pub(super) enum FsReply<T> {
    Ready(Result<T, FsError>),
    Pending(Receiver<Result<T, FsError>>),
}

impl<T> FsReply<T> {
    /// Await either an already-finished local result or a remote channel, so a
    /// handler can be written once for both backends.
    pub(super) async fn resolve(self) -> Result<T, FsError> {
        match self {
            Self::Ready(result) => result,
            Self::Pending(receiver) => receiver.recv().await.unwrap_or_else(|_| {
                Err(FsError::Io(
                    "the file operation ended without a result".to_string(),
                ))
            }),
        }
    }

    /// Take a local result without waiting. Callers that restore state at
    /// startup are local-only and skip anything that would need SFTP.
    pub(super) fn into_ready(self) -> Option<Result<T, FsError>> {
        match self {
            Self::Ready(result) => Some(result),
            Self::Pending(_) => None,
        }
    }

    /// Block until the backend answers. Tests use this to keep the two
    /// backends on one code path without a GPUI context.
    #[cfg(test)]
    pub(super) fn resolve_blocking(self) -> Result<T, FsError> {
        match self {
            Self::Ready(result) => result,
            Self::Pending(receiver) => receiver.recv_blocking().unwrap_or_else(|_| {
                Err(FsError::Io(
                    "the file operation ended without a result".to_string(),
                ))
            }),
        }
    }
}

/// One file-name match, shared by the local walker and the remote `find`
/// prefix of a search.
pub(super) struct ServiceFileName {
    pub path: String,
    pub name: String,
}

/// A workspace search normalized across the local walker and remote grep.
pub(super) struct ServiceSearch {
    pub names: Vec<ServiceFileName>,
    pub hits: Vec<cob_search::SearchHit>,
    pub truncated: bool,
    pub timed_out: bool,
}

impl ServiceSearch {
    fn empty() -> Self {
        Self {
            names: Vec::new(),
            hits: Vec::new(),
            truncated: false,
            timed_out: false,
        }
    }
}

/// Everything needed to run one search, independent of the backend.
pub(super) struct SearchRequest {
    pub query: String,
    pub options: SearchOptions,
    pub mode: SearchMode,
    /// File-name hits and their walk budget (local `Matches` only).
    pub name_limit: usize,
    pub name_timeout: Duration,
    /// Extra excludes applied to the name walk.
    pub excludes: Vec<String>,
    /// Overall remote exec deadline.
    pub timeout: Duration,
    /// Cooperative cancel flag. The caller flips it when this query is
    /// superseded (or the panel closes); the local walker stops between
    /// entries. A remote grep cannot be interrupted, so its result is dropped.
    pub cancel: cob_fs::Cancellation,
}

/// Which match a single replacement targets. Local results carry exact byte
/// offsets; remote grep reports a line, so the first match on it is replaced.
pub(super) enum ReplaceLocation {
    Bytes { start: usize, end: usize },
    Line(usize),
}

pub(super) struct ServiceUpdatedFile {
    pub path: String,
    pub text: String,
    pub etag: String,
    pub size: u64,
}

/// Result of a Replace All over either backend. `updated` carries the rewritten
/// remote text so open remote tabs can follow it without another SFTP read.
pub(super) struct ServiceReplace {
    pub outcome: cob_search::ReplaceOutcome,
    pub updated: Vec<ServiceUpdatedFile>,
}

/// Localized messages the backend cannot produce itself.
pub(super) struct ReplaceMessages {
    pub timed_out: String,
    pub truncated: String,
    pub too_large: String,
}

/// One file restored by Replace All undo.
pub(super) struct ReplacementRestore {
    pub path: String,
    pub text: String,
    pub encoding: TextEncoding,
    pub eol: LineEnding,
}

/// How a move resolves a name that already exists in the target directory.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MovePolicy {
    Overwrite,
    KeepBoth,
}

/// One paste/move request. `policy` is `None` while the UI first asks whether
/// to overwrite; the backend reports `needs_confirmation` in that case.
pub(super) struct PasteRequest {
    pub paths: Vec<String>,
    pub cut: bool,
    pub target_dir: String,
    pub policy: Option<MovePolicy>,
    /// Localized "too many copies in the target folder".
    pub too_many: String,
}

/// File operations recorded in the order they ran, so the UI's undo batch can
/// replay them in reverse.
pub(super) enum PasteUndo {
    Trashed { path: String },
    Moved { from: String, to: String },
    Copied { path: String },
}

#[derive(Default)]
pub(super) struct PasteOutcome {
    pub destinations: Vec<String>,
    pub source_dirs: Vec<String>,
    pub renames: Vec<(String, String)>,
    pub undo: Vec<PasteUndo>,
    pub error: Option<String>,
    pub needs_confirmation: bool,
}

enum Backup {
    Remote(String),
    Trash,
}

/// A file read normalized across backends.
pub(super) struct ServiceFile {
    pub content: FileContent,
    /// Raw bytes for a remote image. The local viewer can re-read the file, but
    /// a remote image has to be written to the temp cache before GPUI decodes
    /// it, so the fetched bytes travel with the read.
    pub remote_bytes: Option<Vec<u8>>,
}

/// Raw bytes plus the SFTP metadata a diff tab needs. `read_file` decodes the
/// text for the editor; a diff keeps the bytes so binary detection, the
/// truncation flag and the encoding/EOL round-trip stay exact.
pub(super) struct ServiceRawFile {
    pub bytes: Vec<u8>,
    pub mtime: u64,
    pub size: u64,
    pub etag: String,
    pub encoding: TextEncoding,
    pub eol: LineEnding,
}

/// One side of a file-to-file comparison. Unlike a Git diff, this only needs
/// the original bytes and whether the backend had to truncate the read.
pub(super) struct ServiceComparisonFile {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

#[derive(Clone)]
pub(super) enum FilesService {
    Local(LocalFs),
    Remote(RemoteFs),
}

/// Borrowed form of [`FilesService`] for render paths.
///
/// A `FilesService` owns its backend; cloning one per painted frame would
/// clone a `RemoteFs` root and excludes list. Render code only needs identity
/// and the root display, so it borrows instead.
pub(super) enum FilesServiceRef<'a> {
    Local(&'a LocalFs),
    Remote(&'a RemoteFs),
}

impl FilesServiceRef<'_> {
    pub(super) fn is_remote(&self) -> bool {
        matches!(self, Self::Remote(_))
    }

    pub(super) fn root_display(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Local(fs) => fs.root().to_string_lossy(),
            Self::Remote(fs) => std::borrow::Cow::Borrowed(fs.root()),
        }
    }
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

    /// Workspace root as a path. Only meaningful for the local backend; a
    /// remote root is a POSIX string, so callers that need containment must
    /// use [`Self::is_remote`] first.
    pub(super) fn root_path(&self) -> PathBuf {
        match self {
            Self::Local(fs) => fs.root().to_path_buf(),
            Self::Remote(fs) => PathBuf::from(fs.root()),
        }
    }

    /// The remote backend, when this service drives one. The diff tab keeps
    /// this handle for saving, so it does not open a second channel.
    pub(super) fn remote(&self) -> Option<&RemoteFs> {
        match self {
            Self::Local(_) => None,
            Self::Remote(fs) => Some(fs),
        }
    }

    /// Whether an entry exists. Permission failures count as "not there",
    /// matching the callers that only need to decide whether to ask the user.
    pub(super) fn exists(&self, path: &str) -> FsReply<bool> {
        match self {
            Self::Local(fs) => FsReply::Ready(Ok(fs.stat(path).is_ok())),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move { fs.exists(&path).await })
            }
        }
    }

    pub(super) fn copy(&self, from: &str, to: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.copy(from, to)),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let from = from.to_string();
                let to = to.to_string();
                pending(async move { fs.copy(&from, &to).await })
            }
        }
    }

    /// Restore a local file from the system trash. The remote backend has no
    /// recycle bin, so callers only use this after a local delete.
    pub(super) fn restore_from_trash(&self, path: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.restore_from_trash(path)),
            Self::Remote(_) => FsReply::Ready(Err(FsError::Io(
                "the remote workspace has no recycle bin".to_string(),
            ))),
        }
    }

    /// Move an entry to the system trash and report the outcome. Undo of a
    /// create/copy runs on the UI thread and needs a synchronous answer, so
    /// this stays out of the worker-thread `delete` path.
    pub(super) fn trash(&self, path: &str) -> FsReply<DeleteOutcome> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.delete_to_trash(path)),
            Self::Remote(_) => FsReply::Ready(Err(FsError::Unsupported(
                "the remote workspace has no recycle bin".to_string(),
            ))),
        }
    }

    /// Paste or move a set of paths into `target_dir` on this backend.
    ///
    /// Copies take a unique `name copy` destination. Moves ask first when a
    /// name exists (`policy == None`); the overwrite strategy differs by
    /// backend: local targets go to the recycle bin (undoable), remote targets
    /// are renamed aside and removed after the move lands.
    pub(super) fn paste(&self, request: PasteRequest) -> Receiver<Result<PasteOutcome, String>> {
        let service = self.clone();
        async_task(async move {
            let PasteRequest {
                paths,
                cut,
                target_dir,
                policy,
                too_many,
            } = request;
            let source_dirs = paths
                .iter()
                .filter(|path| !path.is_empty())
                .map(|path| parent_of(path))
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect();
            let mut outcome = PasteOutcome {
                source_dirs,
                ..PasteOutcome::default()
            };
            // A move that would replace a name asks before touching anything.
            if cut && policy.is_none() {
                for source in &paths {
                    if source.is_empty() || parent_of(source) == target_dir {
                        continue;
                    }
                    let destination = join_name(&target_dir, last_segment(source));
                    if service
                        .exists(&destination)
                        .resolve()
                        .await
                        .map_err(|error| error.to_string())?
                    {
                        outcome.needs_confirmation = true;
                        return Ok(outcome);
                    }
                }
            }
            let overwrite = cut && policy == Some(MovePolicy::Overwrite);
            for source in &paths {
                if source.is_empty() {
                    continue;
                }
                if cut && parent_of(source) == target_dir {
                    outcome.destinations.push(source.clone());
                    continue;
                }
                let name = last_segment(source);
                let destination = if overwrite {
                    join_name(&target_dir, name)
                } else {
                    match unique_destination(&service, &target_dir, name).await? {
                        Some(destination) => destination,
                        None => {
                            outcome.error = Some(format!("{too_many}: {name}"));
                            break;
                        }
                    }
                };
                let mut backup = None;
                if overwrite
                    && service
                        .exists(&destination)
                        .resolve()
                        .await
                        .unwrap_or(false)
                {
                    if service.is_remote() {
                        let backup_path = format!("{}.cobdeck-old-{}", destination, now_millis());
                        if let Err(error) =
                            service.rename(&destination, &backup_path).resolve().await
                        {
                            outcome.error = Some(error.to_string());
                            break;
                        }
                        backup = Some(Backup::Remote(backup_path));
                    } else {
                        match service.delete(&destination, true, true).resolve().await {
                            Ok(DeleteOutcome::Recycled) => backup = Some(Backup::Trash),
                            Ok(DeleteOutcome::Permanent) => {}
                            Err(error) => {
                                outcome.error = Some(error.to_string());
                                break;
                            }
                        }
                    }
                }
                let result = if cut {
                    service.rename(source, &destination).resolve().await
                } else {
                    service.copy(source, &destination).resolve().await
                };
                match result {
                    Ok(()) => {
                        match backup {
                            Some(Backup::Remote(path)) => {
                                // The move landed; the old entry is no longer
                                // needed. The remote side has no undo for it.
                                let _ = service.delete(&path, true, false).resolve().await;
                            }
                            Some(Backup::Trash) => {
                                // Reverse undo moves the source back first,
                                // then restores the displaced target.
                                outcome.undo.push(PasteUndo::Trashed {
                                    path: destination.clone(),
                                });
                            }
                            None => {}
                        }
                        if cut {
                            outcome.renames.push((source.clone(), destination.clone()));
                            outcome.undo.push(PasteUndo::Moved {
                                from: source.clone(),
                                to: destination.clone(),
                            });
                        } else {
                            outcome.undo.push(PasteUndo::Copied {
                                path: destination.clone(),
                            });
                        }
                        outcome.destinations.push(destination);
                    }
                    Err(error) => {
                        // Put a displaced target back instead of leaving the
                        // operation half-done.
                        match backup {
                            Some(Backup::Remote(path)) => {
                                let _ = service.rename(&path, &destination).resolve().await;
                            }
                            Some(Backup::Trash) => {
                                let _ = service.restore_from_trash(&destination).resolve().await;
                            }
                            None => {}
                        }
                        outcome.error = Some(error.to_string());
                        break;
                    }
                }
            }
            Ok(outcome)
        })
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

    /// Raw bytes with the metadata a diff tab records for saving. The local
    /// diff reads its line model instead, so only the remote backend answers.
    pub(super) fn read_raw(&self, path: &str) -> FsReply<ServiceRawFile> {
        match self {
            Self::Local(_) => FsReply::Ready(Err(FsError::Unsupported(
                "a local diff reads the line model instead of raw bytes".to_string(),
            ))),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move {
                    fs.read_file(&path).await.map(|file| ServiceRawFile {
                        bytes: file.bytes,
                        mtime: file.mtime,
                        size: file.size,
                        etag: file.etag,
                        encoding: file.encoding,
                        eol: file.eol,
                    })
                })
            }
        }
    }

    /// Read one side of a file-to-file comparison. Local files keep their raw
    /// bytes so encoding, line endings and binary detection match the file on
    /// disk; remote files reuse the SFTP read already used by the editor.
    pub(super) fn read_comparison_file(&self, path: &str) -> FsReply<ServiceComparisonFile> {
        match self {
            Self::Local(fs) => {
                FsReply::Ready(fs.read_bytes(path).map(|bytes| ServiceComparisonFile {
                    bytes,
                    truncated: false,
                }))
            }
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move {
                    fs.read_file(&path).await.map(|file| ServiceComparisonFile {
                        bytes: file.bytes,
                        truncated: file.truncated,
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
            Self::Local(fs) => {
                // The write ends with `fsync` plus an atomic rename; running it
                // here froze the UI for the duration of the file. It now runs
                // on a worker and the result arrives exactly like a remote one.
                let fs = fs.clone();
                let path = path.to_string();
                let text = text.to_string();
                let expected = expected_etag.map(str::to_string);
                pending_write(move || {
                    fs.write_file_encoded(&path, &text, encoding, eol, expected.as_deref(), force)
                })
            }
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
                    // The probe only decides whether the shell has to ask
                    // first; Windows remains the authority on whether the bin
                    // can take the entry. A failed probe must not destroy it.
                    let result = if to_trash {
                        fs.delete_to_trash_with(&path, TrashPrompt::ConfirmPermanent)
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

    /// File-name matches for Quick Open and the FILES quick search. The local
    /// walker answers directly; the remote backend reuses the Matches plan,
    /// whose `find` step is the only place that lists remote paths, and keeps
    /// just its ranked names. Without this the command palette showed no
    /// files at all in a remote window.
    pub(super) fn find_names(
        &self,
        query: String,
        limit: usize,
        timeout: Duration,
        excludes: Vec<String>,
    ) -> Receiver<Result<Vec<ServiceFileName>, String>> {
        match self {
            Self::Local(fs) => {
                let mut fs = fs.clone();
                worker(move || {
                    fs.set_excludes(excludes);
                    fs.find_with_timeout(&query, limit, timeout)
                        .map(|hits| {
                            hits.into_iter()
                                .map(|hit| ServiceFileName {
                                    path: hit.path,
                                    name: hit.name,
                                })
                                .collect()
                        })
                        .map_err(|error| error.to_string())
                })
            }
            Self::Remote(_) => {
                let service = self.clone();
                let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
                let request = SearchRequest {
                    query,
                    options: SearchOptions {
                        limit: 0,
                        timeout_ms,
                        exclude: excludes,
                        ..SearchOptions::default()
                    },
                    mode: SearchMode::Matches { limit },
                    name_limit: limit,
                    name_timeout: timeout,
                    excludes: Vec::new(),
                    timeout,
                    cancel: cob_fs::Cancellation::new(),
                };
                async_task(async move {
                    match service.search(request).recv().await {
                        Ok(Ok(found)) => Ok(found.names),
                        Ok(Err(error)) => Err(error),
                        Err(_) => Err("the remote name search ended without a result".to_string()),
                    }
                })
            }
        }
    }

    /// Run one search. The local walker and remote grep are selected here so
    /// the SEARCH panel and palette do not branch on the backend.
    pub(super) fn search(&self, request: SearchRequest) -> Receiver<Result<ServiceSearch, String>> {
        let SearchRequest {
            query,
            options,
            mode,
            name_limit,
            name_timeout,
            excludes,
            timeout,
            cancel,
        } = request;
        match self {
            Self::Local(fs) => {
                let root = fs.root().to_path_buf();
                worker(move || {
                    let include_names = matches!(mode, SearchMode::Matches { .. });
                    let names = if include_names {
                        LocalFs::new(&root)
                            .ok()
                            .map(|mut fs| {
                                fs.set_excludes(excludes);
                                fs.find_with_timeout_cancelled(
                                    &query,
                                    name_limit,
                                    name_timeout,
                                    &cancel,
                                )
                                .unwrap_or_default()
                            })
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let names_truncated = include_names && names.len() >= name_limit;
                    let response =
                        cob_search::search_cancellable(&root, &query, &options, Some(&cancel))
                            .map_err(|error| error.to_string())?;
                    Ok(ServiceSearch {
                        names: names
                            .into_iter()
                            .map(|hit| ServiceFileName {
                                path: hit.path,
                                name: hit.name,
                            })
                            .collect(),
                        hits: response.hits,
                        truncated: response.truncated || names_truncated,
                        timed_out: response.timed_out,
                    })
                })
            }
            Self::Remote(fs) => {
                let remote = fs.clone();
                async_task(async move {
                    if cancel.is_cancelled() {
                        return Ok(ServiceSearch::empty());
                    }
                    let plan = SearchPlan::new(options, mode);
                    let command =
                        plan.remote_command(remote.root(), &query, cob_session::posix_quote);
                    let output = remote
                        .control()
                        .exec(&command, timeout, 1024 * 1024)
                        .await
                        .map_err(|error| format!("{error:#}"))?;
                    if cancel.is_cancelled() {
                        // The remote grep cannot be interrupted; drop its
                        // output instead of parsing a result nobody wants.
                        return Ok(ServiceSearch::empty());
                    }
                    let stdout = output.stdout_text();
                    match mode {
                        SearchMode::Matches { .. } => {
                            let parsed = plan
                                .parse_remote(&stdout, &query, ParseCaps::default())
                                .ok_or_else(|| {
                                let stderr = output.stderr_text();
                                if stderr.trim().is_empty() {
                                    "remote search failed".to_string()
                                } else {
                                    stderr.trim().to_string()
                                }
                            })?;
                            Ok(ServiceSearch {
                                names: parsed
                                    .files
                                    .into_iter()
                                    .map(|hit| ServiceFileName {
                                        path: hit.path,
                                        name: hit.name,
                                    })
                                    .collect(),
                                hits: parsed
                                    .contents
                                    .into_iter()
                                    .map(remote_content_hit)
                                    .collect(),
                                truncated: parsed.truncated,
                                timed_out: output.timed_out,
                            })
                        }
                        SearchMode::Content { limit } | SearchMode::Files { limit } => {
                            let hits = parse_grep_lines(&stdout, limit)
                                .into_iter()
                                .map(remote_content_hit)
                                .collect();
                            Ok(ServiceSearch {
                                names: Vec::new(),
                                hits,
                                truncated: false,
                                timed_out: output.timed_out,
                            })
                        }
                    }
                })
            }
        }
    }

    /// Replace one match and write the file back with its encoding, line
    /// endings and etag preserved.
    pub(super) fn replace_one(
        &self,
        path: String,
        location: ReplaceLocation,
        query: String,
        replacement: String,
        options: SearchOptions,
    ) -> Receiver<Result<(), String>> {
        let service = self.clone();
        async_task(async move {
            let file = service
                .read_file(&path)
                .resolve()
                .await
                .map_err(|error| error.to_string())?;
            let updated = replace_in_file(
                &file.content.text,
                &location,
                &query,
                &replacement,
                &options,
            )?;
            service
                .write_file_encoded(
                    &path,
                    &updated,
                    file.content.encoding,
                    file.content.eol,
                    Some(file.content.etag.as_str()),
                    false,
                )
                .resolve()
                .await
                .map_err(|error| error.to_string())?;
            Ok(())
        })
    }

    /// Replace every match below the workspace root.
    pub(super) fn replace_all(
        &self,
        query: String,
        replacement: String,
        options: SearchOptions,
        messages: ReplaceMessages,
    ) -> Receiver<Result<ServiceReplace, String>> {
        match self {
            Self::Local(fs) => {
                let root = fs.root().to_path_buf();
                worker(move || {
                    cob_search::replace_all(&root, &query, &replacement, &options)
                        .map(|outcome| ServiceReplace {
                            outcome,
                            updated: Vec::new(),
                        })
                        .map_err(|error| error.to_string())
                })
            }
            Self::Remote(fs) => {
                let remote = fs.clone();
                async_task(async move {
                    let command =
                        SearchPlan::new(options.clone(), SearchMode::Files { limit: 20_000 })
                            .remote_command(remote.root(), &query, cob_session::posix_quote);
                    let mut previous = Vec::new();
                    let mut replacements = 0usize;
                    let mut errors = Vec::new();
                    let mut updated_files = Vec::new();
                    let listing = match remote
                        .control()
                        .exec(&command, Duration::from_secs(30), 1024 * 1024)
                        .await
                    {
                        Ok(output) => output,
                        Err(error) => {
                            errors.push(format!("{error:#}"));
                            return Ok(ServiceReplace {
                                outcome: cob_search::ReplaceOutcome {
                                    errors,
                                    ..cob_search::ReplaceOutcome::default()
                                },
                                updated: updated_files,
                            });
                        }
                    };
                    if listing.timed_out {
                        errors.push(messages.timed_out.clone());
                    }
                    if listing.exit_status.is_some_and(|status| status != 0)
                        && listing.stdout_text().trim().is_empty()
                    {
                        let error = listing.stderr_text();
                        errors.push(if error.trim().is_empty() {
                            "remote search failed".to_string()
                        } else {
                            error.trim().to_string()
                        });
                    }
                    let mut listing_text = listing.stdout_text();
                    if listing.truncated {
                        // The output cap can cut the last path in half; process
                        // only complete lines and tell the user the list is
                        // partial.
                        if let Some(index) = listing_text.rfind('\n') {
                            listing_text.truncate(index + 1);
                        } else {
                            listing_text.clear();
                        }
                        errors.push(messages.truncated.clone());
                    }
                    let paths = cob_search::plan::parse_file_list(&listing_text);
                    if paths.is_empty() {
                        return Ok(ServiceReplace {
                            outcome: cob_search::ReplaceOutcome {
                                errors,
                                ..cob_search::ReplaceOutcome::default()
                            },
                            updated: updated_files,
                        });
                    }
                    let mut changed_paths = Vec::new();
                    for path in &paths {
                        let content = match remote.read_file(path).await {
                            Ok(content) => content,
                            Err(error) => {
                                errors.push(format!("{path}: {error}"));
                                continue;
                            }
                        };
                        if content.truncated {
                            // Writing the visible prefix back would truncate
                            // the file permanently; skip it and report why.
                            errors.push(format!("{path}: {}", messages.too_large));
                            continue;
                        }
                        let (updated, count) = match cob_search::replace_all_in_text(
                            &content.text,
                            &query,
                            &replacement,
                            &options,
                        ) {
                            Ok(result) => result,
                            Err(error) => {
                                errors.push(format!("{path}: {error}"));
                                continue;
                            }
                        };
                        if count == 0 {
                            continue;
                        }
                        match remote
                            .write_file_encoded(
                                path,
                                &updated,
                                content.encoding,
                                content.eol,
                                Some(content.etag.as_str()),
                                false,
                            )
                            .await
                        {
                            Ok(etag) => {
                                replacements += count;
                                changed_paths.push(path.clone());
                                updated_files.push(ServiceUpdatedFile {
                                    path: path.clone(),
                                    text: updated.clone(),
                                    etag,
                                    size: updated.len() as u64,
                                });
                                previous.push(cob_search::ReplacePrevious {
                                    path: path.to_string(),
                                    text: content.text,
                                    encoding: content.encoding,
                                    eol: content.eol,
                                });
                            }
                            Err(error) => errors.push(format!("{path}: {error}")),
                        }
                    }
                    Ok(ServiceReplace {
                        outcome: cob_search::ReplaceOutcome {
                            changed_paths,
                            replacements,
                            errors,
                            previous,
                            ..cob_search::ReplaceOutcome::default()
                        },
                        updated: updated_files,
                    })
                })
            }
        }
    }

    /// Undo a Replace All by writing the recorded originals back. Errors are
    /// collected per path so one failure does not stop the rest.
    pub(super) fn restore_replacements(
        &self,
        entries: Vec<ReplacementRestore>,
    ) -> Receiver<Result<Vec<String>, String>> {
        let service = self.clone();
        async_task(async move {
            let mut errors = Vec::new();
            for entry in entries {
                if let Err(error) = service
                    .write_file_encoded(
                        &entry.path,
                        &entry.text,
                        entry.encoding,
                        entry.eol,
                        None,
                        true,
                    )
                    .resolve()
                    .await
                {
                    errors.push(format!("{}: {error}", entry.path));
                }
            }
            Ok(errors)
        })
    }
}

/// Run a blocking local operation off the UI thread.
fn worker<T, E>(work: impl FnOnce() -> Result<T, E> + Send + 'static) -> Receiver<Result<T, E>>
where
    T: Send + 'static,
    E: Send + 'static,
{
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send_blocking(work());
    });
    rx
}

/// Run an asynchronous operation on the shared SSH runtime.
fn async_task<T, E>(
    future: impl Future<Output = Result<T, E>> + Send + 'static,
) -> Receiver<Result<T, E>>
where
    T: Send + 'static,
    E: Send + 'static,
{
    let (tx, rx) = async_channel::bounded(1);
    runtime::runtime().spawn(async move {
        let _ = tx.send(future.await).await;
    });
    rx
}

fn parent_of(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(parent, _)| parent.to_string())
        .unwrap_or_default()
}

fn last_segment(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn join_name(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0)
}

fn split_name_extension(name: &str) -> (String, String) {
    match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_string(), extension.to_string()),
        _ => (name.to_string(), String::new()),
    }
}

fn copy_name(stem: &str, extension: &str, index: usize) -> String {
    let suffix = if index == 1 {
        " copy".to_string()
    } else {
        format!(" copy {index}")
    };
    if extension.is_empty() {
        format!("{stem}{suffix}")
    } else {
        format!("{stem}{suffix}.{extension}")
    }
}

/// First free `name`, `name copy`, `name copy 2`, … under `dir`. Probing the
/// backend per candidate keeps local and remote naming identical; a target
/// that cannot be named after 1000 copies yields `None`.
async fn unique_destination(
    service: &FilesService,
    dir: &str,
    name: &str,
) -> Result<Option<String>, String> {
    let candidate = join_name(dir, name);
    if !service
        .exists(&candidate)
        .resolve()
        .await
        .map_err(|error| error.to_string())?
    {
        return Ok(Some(candidate));
    }
    let (stem, extension) = split_name_extension(name);
    for index in 1..1000 {
        let next = copy_name(&stem, &extension, index);
        let candidate = join_name(dir, &next);
        if !service
            .exists(&candidate)
            .resolve()
            .await
            .map_err(|error| error.to_string())?
        {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn remote_content_hit(hit: cob_search::plan::RemoteContentHit) -> cob_search::SearchHit {
    cob_search::SearchHit {
        path: hit.path,
        line: hit.line,
        // grep reports line text only; the UI uses this for navigation.
        column: 1,
        preview: hit.preview,
        match_start: 0,
        match_len: 0,
        start: 0,
        end: 0,
        context_before: hit.context_before,
        context_after: hit.context_after,
    }
}

/// Apply one replacement to a buffer. Shared by both backends so regex
/// captures, preserve case and stale-match detection behave the same.
fn replace_in_file(
    text: &str,
    location: &ReplaceLocation,
    query: &str,
    replacement: &str,
    options: &SearchOptions,
) -> Result<String, String> {
    match location {
        ReplaceLocation::Bytes { start, end } => {
            cob_search::replace_at(text, *start, *end, query, replacement, options)
                .map_err(|error| error.to_string())
        }
        ReplaceLocation::Line(line) => {
            let line_index = line.saturating_sub(1);
            let line_start = text
                .split_inclusive('\n')
                .take(line_index)
                .map(str::len)
                .sum::<usize>();
            let line_end = text[line_start..]
                .find('\n')
                .map(|offset| line_start + offset)
                .unwrap_or(text.len());
            let line_text = &text[line_start..line_end];
            let (start, end) = cob_search::find_first_match(line_text, query, options)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "the match moved; run the search again".to_string())?;
            cob_search::replace_at(
                text,
                line_start + start,
                line_start + end,
                query,
                replacement,
                options,
            )
            .map_err(|error| error.to_string())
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

/// Local writes that have not reached the disk yet.
///
/// A save now returns before its bytes are on disk, so the process must be able
/// to wait for the last one before it exits. Remote writes are not counted:
/// they belong to a network session the process cannot flush anyway.
static WRITES_IN_FLIGHT: WriteGate = WriteGate::new();

struct WriteGate {
    count: Mutex<usize>,
    drained: Condvar,
}

/// Decrements the counter when the write it guards is finished (or panicked).
struct WriteInFlight;

impl WriteGate {
    const fn new() -> Self {
        Self {
            count: Mutex::new(0),
            drained: Condvar::new(),
        }
    }

    fn begin(&self) -> WriteInFlight {
        *self
            .count
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) += 1;
        WriteInFlight
    }

    fn finish(&self) {
        let mut count = self
            .count
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *count = count.saturating_sub(1);
        self.drained.notify_all();
    }

    fn wait(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut count = self
            .count
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while *count > 0 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (guard, _) = self
                .drained
                .wait_timeout(count, remaining.min(Duration::from_millis(50)))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            count = guard;
        }
        true
    }
}

impl Drop for WriteInFlight {
    fn drop(&mut self) {
        WRITES_IN_FLIGHT.finish();
    }
}

/// Wait until every local write started so far has reached the disk.
///
/// Called from the window's `Drop`: a save requested in the last frames runs on
/// a worker by design, and the process must not exit before its atomic rename
/// lands.
pub(super) fn wait_for_pending_writes(timeout: Duration) -> bool {
    WRITES_IN_FLIGHT.wait(timeout)
}

/// Run a blocking local write on a worker thread.
fn pending_write<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, FsError> + Send + 'static,
) -> FsReply<T> {
    let (tx, rx) = async_channel::bounded(1);
    let in_flight = WRITES_IN_FLIGHT.begin();
    std::thread::spawn(move || {
        let result = work();
        let _ = tx.send_blocking(result);
        drop(in_flight);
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

    fn workspace(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "{}-fs-service-{}-{name}",
            cob_brand::SLUG,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/alpha.rs"), "let alpha = 1;\nlet beta = 2;\n").unwrap();
        std::fs::write(dir.join("readme.md"), "alpha beta\n").unwrap();
        dir
    }

    fn service(dir: &Path) -> FilesService {
        FilesService::Local(LocalFs::new(dir).unwrap())
    }

    fn options() -> SearchOptions {
        SearchOptions {
            limit: 0,
            timeout_ms: 5_000,
            ..SearchOptions::default()
        }
    }

    #[test]
    fn local_search_returns_names_and_content_through_one_call() {
        let dir = workspace("search");
        let result = service(&dir)
            .search(SearchRequest {
                query: "alpha".to_string(),
                options: options(),
                mode: SearchMode::Matches { limit: 50 },
                name_limit: 40,
                name_timeout: Duration::from_secs(2),
                excludes: Vec::new(),
                timeout: Duration::from_secs(1),
                cancel: cob_fs::Cancellation::new(),
            })
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert!(
            result.names.iter().any(|hit| hit.path == "src/alpha.rs"),
            "names: {:?}",
            result
                .names
                .iter()
                .map(|hit| hit.path.as_str())
                .collect::<Vec<_>>()
        );
        let paths: Vec<&str> = result.hits.iter().map(|hit| hit.path.as_str()).collect();
        assert!(paths.contains(&"src/alpha.rs"));
        assert!(paths.contains(&"readme.md"));
        assert!(result.hits.iter().all(|hit| hit.column > 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn line_replacements_touch_only_the_requested_line() {
        let text = "one\ntwo two\nthree\n";
        let updated =
            replace_in_file(text, &ReplaceLocation::Line(2), "two", "TWO", &options()).unwrap();
        assert_eq!(updated, "one\nTWO two\nthree\n");
    }

    #[test]
    fn byte_replacements_reject_a_stale_range() {
        let error = replace_in_file(
            "one\ntwo\n",
            &ReplaceLocation::Bytes { start: 0, end: 3 },
            "two",
            "x",
            &options(),
        )
        .unwrap_err();
        assert!(error.contains("the match moved"), "{error}");
    }

    #[test]
    fn local_replace_one_and_restore_roundtrip() {
        let dir = workspace("replace-one");
        let service = service(&dir);
        let original = service
            .read_file("src/alpha.rs")
            .resolve_blocking()
            .unwrap();
        service
            .replace_one(
                "src/alpha.rs".to_string(),
                ReplaceLocation::Line(1),
                "alpha".to_string(),
                "omega".to_string(),
                options(),
            )
            .recv_blocking()
            .unwrap()
            .unwrap();
        let changed = service
            .read_file("src/alpha.rs")
            .resolve_blocking()
            .unwrap();
        assert!(changed.content.text.contains("omega"));
        service
            .restore_replacements(vec![ReplacementRestore {
                path: "src/alpha.rs".to_string(),
                text: original.content.text.clone(),
                encoding: original.content.encoding,
                eol: original.content.eol,
            }])
            .recv_blocking()
            .unwrap()
            .unwrap();
        let restored = service
            .read_file("src/alpha.rs")
            .resolve_blocking()
            .unwrap();
        assert_eq!(restored.content.text, original.content.text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incremental_copy_names_are_portable() {
        assert_eq!(copy_name("main", "rs", 1), "main copy.rs");
        assert_eq!(copy_name("main", "rs", 2), "main copy 2.rs");
        assert_eq!(copy_name("src", "", 1), "src copy");
        assert_eq!(
            split_name_extension(".env"),
            (".env".to_string(), String::new())
        );
    }

    #[test]
    fn copy_paste_uses_one_naming_rule_for_the_local_backend() {
        let dir = workspace("paste-copy");
        std::fs::create_dir_all(dir.join("dst")).unwrap();
        let paste = || {
            service(&dir)
                .paste(PasteRequest {
                    paths: vec!["readme.md".to_string()],
                    cut: false,
                    target_dir: "dst".to_string(),
                    policy: None,
                    too_many: "too many".to_string(),
                })
                .recv_blocking()
                .unwrap()
                .unwrap()
        };
        let first = paste();
        assert_eq!(first.destinations, vec!["dst/readme.md".to_string()]);
        assert!(matches!(first.undo[0], PasteUndo::Copied { .. }));
        assert!(dir.join("readme.md").exists(), "a copy keeps the source");
        let second = paste();
        assert_eq!(
            second.destinations,
            vec!["dst/readme copy.md".to_string()],
            "the second copy takes the incremental name"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_conflict_asks_before_touching_anything() {
        let dir = workspace("paste-conflict");
        std::fs::create_dir_all(dir.join("dst")).unwrap();
        std::fs::write(dir.join("dst/readme.md"), "existing").unwrap();
        let outcome = service(&dir)
            .paste(PasteRequest {
                paths: vec!["readme.md".to_string()],
                cut: true,
                target_dir: "dst".to_string(),
                policy: None,
                too_many: "too many".to_string(),
            })
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert!(outcome.needs_confirmation);
        assert!(outcome.destinations.is_empty());
        assert!(dir.join("readme.md").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("dst/readme.md")).unwrap(),
            "existing"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keep_both_moves_to_an_incremental_name() {
        let dir = workspace("paste-keep-both");
        std::fs::create_dir_all(dir.join("dst")).unwrap();
        std::fs::write(dir.join("dst/readme.md"), "existing").unwrap();
        let outcome = service(&dir)
            .paste(PasteRequest {
                paths: vec!["readme.md".to_string()],
                cut: true,
                target_dir: "dst".to_string(),
                policy: Some(MovePolicy::KeepBoth),
                too_many: "too many".to_string(),
            })
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert_eq!(outcome.destinations, vec!["dst/readme copy.md".to_string()]);
        assert!(!dir.join("readme.md").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("dst/readme.md")).unwrap(),
            "existing"
        );
        assert!(matches!(
            outcome.undo[0],
            PasteUndo::Moved { ref from, ref to }
                if from == "readme.md" && to == "dst/readme copy.md"
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_replace_all_and_restore_roundtrip() {
        let dir = workspace("replace-all");
        let service = service(&dir);
        let result = service
            .replace_all(
                "alpha".to_string(),
                "omega".to_string(),
                options(),
                ReplaceMessages {
                    timed_out: String::new(),
                    truncated: String::new(),
                    too_large: String::new(),
                },
            )
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert_eq!(result.outcome.replacements, 2);
        assert_eq!(result.outcome.changed_paths.len(), 2);
        assert_eq!(result.updated.len(), 0);
        service
            .restore_replacements(
                result
                    .outcome
                    .previous
                    .into_iter()
                    .map(|entry| ReplacementRestore {
                        path: entry.path,
                        text: entry.text,
                        encoding: entry.encoding,
                        eol: entry.eol,
                    })
                    .collect(),
            )
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert!(
            std::fs::read_to_string(dir.join("src/alpha.rs"))
                .unwrap()
                .contains("alpha")
        );
        assert!(
            std::fs::read_to_string(dir.join("readme.md"))
                .unwrap()
                .contains("alpha")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_local_service_has_no_remote_handle() {
        let dir = workspace("remote-handle");
        assert!(service(&dir).remote().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Opt-in end-to-end run of the desktop file/search service against a real
/// host (SFTP + remote `find`/`grep`). Credentials come from the
/// `COBDECK_TEST_SSH_*` environment variables only and are never written down;
/// the test creates a scratch directory under `/tmp` and removes it again.
///
/// ```text
/// COBDECK_TEST_SSH_HOST=example COBDECK_TEST_SSH_USER=me \
/// COBDECK_TEST_SSH_PASSWORD=... COBDECK_TEST_SSH_PORT=22 \
/// cargo test -p cobdeck fs_service::remote_e2e -- --ignored --nocapture
/// ```
#[cfg(test)]
mod remote_e2e {
    use super::*;
    use cob_search::plan::SearchMode;
    use cob_ssh::{SshAuth, SshControl};

    fn config() -> Option<cob_ssh::SshConfig> {
        let host = std::env::var("COBDECK_TEST_SSH_HOST").ok()?;
        let user = std::env::var("COBDECK_TEST_SSH_USER").ok()?;
        let password = std::env::var("COBDECK_TEST_SSH_PASSWORD").ok()?;
        let port = std::env::var("COBDECK_TEST_SSH_PORT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(22);
        let known_hosts =
            std::env::temp_dir().join(format!("{}-remote-e2e-known-hosts", cob_brand::SLUG));
        Some(cob_ssh::SshConfig {
            host,
            port,
            user,
            auth: SshAuth::Password(password.into()),
            cols: 100,
            rows: 30,
            scrollback: 1_000,
            accept_unknown_host_key: true,
            known_hosts_path: Some(known_hosts),
            known_hosts_fallback_path: None,
            inactivity_timeout: None,
        })
    }

    async fn exec(control: &SshControl, command: &str) {
        let output = control
            .exec(command, Duration::from_secs(15), 64 * 1024)
            .await
            .expect("remote exec");
        assert!(
            !output.timed_out && !output.rejected,
            "remote command failed: {command}"
        );
    }

    #[test]
    #[ignore = "requires COBDECK_TEST_SSH_* and a disposable host"]
    fn a_real_remote_workspace_round_trips_through_the_service() {
        let Some(config) = config() else {
            eprintln!("skipped: COBDECK_TEST_SSH_* is not set");
            return;
        };
        runtime::runtime().block_on(async move {
            let session = cob_ssh::connect_session(config).await.expect("ssh connect");
            let control = session.control.clone();
            let root = format!(
                "/tmp/{}-service-e2e-{}-{}",
                cob_brand::SLUG,
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock")
                    .as_nanos()
            );
            exec(&control, &format!("mkdir -p {root}")).await;
            let fs = RemoteFs::connect(control.clone(), root.clone())
                .await
                .expect("remote fs");
            let service = FilesService::Remote(fs);

            // Create, write and read back through the service.
            service.create_dir("sub").resolve().await.unwrap();
            service.create_file("sub/a.txt").resolve().await.unwrap();
            service
                .write_file_encoded(
                    "sub/a.txt",
                    "alpha\nbeta\n",
                    TextEncoding::Utf8,
                    LineEnding::Lf,
                    None,
                    false,
                )
                .resolve()
                .await
                .unwrap();
            let file = service.read_file("sub/a.txt").resolve().await.unwrap();
            assert!(file.content.text.contains("alpha"), "read back the write");

            // Quick Open names: the remote backend ranks the Matches plan's
            // `find` listing, so the palette has files in a remote window.
            let names = service
                .find_names("a.txt".to_string(), 30, Duration::from_secs(10), Vec::new())
                .recv()
                .await
                .expect("name search reply")
                .expect("name search");
            assert!(
                names.iter().any(|name| name.path.ends_with("sub/a.txt")),
                "name search returned {:?}",
                names.iter().map(|name| &name.path).collect::<Vec<_>>()
            );

            // Content matches come from remote `grep -n`.
            let options = SearchOptions {
                limit: 0,
                timeout_ms: 10_000,
                ..SearchOptions::default()
            };
            let found = service
                .search(SearchRequest {
                    query: "alpha".to_string(),
                    options: options.clone(),
                    mode: SearchMode::Content { limit: 100 },
                    name_limit: 100,
                    name_timeout: Duration::from_secs(10),
                    excludes: Vec::new(),
                    timeout: Duration::from_secs(15),
                    cancel: cob_fs::Cancellation::new(),
                })
                .recv()
                .await
                .expect("search reply")
                .expect("search");
            assert!(
                found.hits.iter().any(|hit| hit.path.ends_with("sub/a.txt")),
                "content search returned {:?}",
                found.hits
            );

            // Replace All rewrites the file over SFTP.
            let replaced = service
                .replace_all(
                    "alpha".to_string(),
                    "omega".to_string(),
                    options,
                    ReplaceMessages {
                        timed_out: "timed out".to_string(),
                        truncated: "truncated".to_string(),
                        too_large: "too large".to_string(),
                    },
                )
                .recv()
                .await
                .expect("replace reply")
                .expect("replace");
            assert_eq!(replaced.outcome.replacements, 1);
            let rewritten = service.read_file("sub/a.txt").resolve().await.unwrap();
            assert!(rewritten.content.text.contains("omega"), "replace landed");

            // Copy, then move through the shared paste path.
            service
                .copy("sub/a.txt", "sub/b.txt")
                .resolve()
                .await
                .unwrap();
            let moved = service
                .paste(PasteRequest {
                    paths: vec!["sub/b.txt".to_string()],
                    cut: true,
                    target_dir: String::new(),
                    policy: None,
                    too_many: "too many copies".to_string(),
                })
                .recv()
                .await
                .expect("paste reply")
                .expect("paste");
            assert_eq!(moved.destinations, vec!["b.txt".to_string()]);

            // Recursive delete, then remove the scratch directory.
            service.delete("sub", true, false).resolve().await.unwrap();
            assert!(matches!(service.exists("sub").resolve().await, Ok(false)));
            exec(&control, &format!("rm -rf {root}")).await;
        });
    }
}
