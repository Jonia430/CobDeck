//! One workspace file backend: the local `cob-fs` reader or the SFTP
//! `cob-remote` reader.
//!
//! `LocalFs` is synchronous and `RemoteFs` runs on the Tokio runtime, so a
//! caller receives an [`FsReply`]: a finished local result or a channel that
//! delivers the remote one later. This keeps one copy of the file logic in the
//! shell instead of a local and a remote branch at every call site.
//!
//! Remote reads/writes always run off the UI thread. A local directory
//! listing also runs on the blocking pool; a local file read stays
//! synchronous because opening a file is short, while a local save is only
//! worth moving to a worker once the editor flow is ready for it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_channel::Receiver;
use cob_fs::{
    Cancellation, DeleteOutcome, Entry, EntryKind, FileContent, FindHit, FsError, LineEnding,
    Listing, LocalFs, TextEncoding, WriteResult,
};
use cob_remote::{RemoteEntry, RemoteFs, RemoteFsError, RemoteKind, RemoteListing, RemoteStat};
use cob_search::SearchOptions;
use cob_search::ignore_rules::IgnoreRules;
use cob_search::plan::{
    IGNORE_FILE_LIMIT, MARKER, ParseCaps, RemoteSearchOutput, RemoteStageStatus, SIGPIPE_EXIT,
    SearchMode, SearchPlan, parse_grep_lines, split_remote_status,
};
use cob_server_bootstrap::ServerTarget;
use cob_server_client::ClientIdentity;
use cob_ssh::SshControl;

use crate::i18n::tr;
use crate::runtime;
use crate::search_model::{ContentFileRow, group_remote_hits};
use crate::server_backend::ServerFs;

/// Remote content hits plus the walk caps the local backend also reports.
#[derive(Default)]
pub(crate) struct RemoteContentResult {
    pub files: Vec<ContentFileRow>,
    pub truncated: bool,
    pub timed_out: bool,
}

/// File-name hits plus the walk caps the SEARCH panel reports.
#[derive(Default)]
pub(crate) struct NameSearchResult {
    pub hits: Vec<FindHit>,
    pub truncated: bool,
    pub timed_out: bool,
}

/// A result a synchronous backend can return immediately and an asynchronous
/// one delivers through a channel.
pub(crate) enum FsReply<T> {
    Ready(Result<T, FsError>),
    Pending(Receiver<Result<T, FsError>>),
}

/// Raw bytes and the content revision used to key a cached remote image.
pub(crate) struct RemoteImage {
    pub bytes: Vec<u8>,
    pub etag: String,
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
    Server(ServerFs),
}

impl Backend {
    pub(crate) fn local(root: &Path) -> Result<Self, FsError> {
        LocalFs::new(root).map(Self::Local)
    }

    /// Open one explicit local file that is outside the active workspace.
    ///
    /// The backend is rooted at the file's parent, so the editor keeps the
    /// usual containment checks for reloads and saves while the command
    /// palette can still address a file anywhere the user points it at.
    pub(crate) fn external_local_file(path: &Path) -> Result<(Self, String, FileContent), FsError> {
        let canonical = std::fs::canonicalize(path)
            .map_err(|_| FsError::NotFound(path.display().to_string()))?;
        if !canonical.is_file() {
            return Err(FsError::BadPath(path.display().to_string()));
        }
        let parent = canonical
            .parent()
            .ok_or_else(|| FsError::BadPath(canonical.display().to_string()))?
            .to_path_buf();
        let backend_path = canonical
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| FsError::BadPath(canonical.display().to_string()))?
            .to_string();
        let backend = Self::local(&parent)?;
        let content = match backend.read_file(&backend_path) {
            FsReply::Ready(result) => result?,
            FsReply::Pending(_) => {
                return Err(FsError::Unsupported(
                    "local file read returned asynchronously".to_string(),
                ));
            }
        };
        let mut content = content;
        content.path = canonical.to_string_lossy().into_owned();
        content.abs_path = canonical;
        content.root = Some(parent);
        Ok((backend, backend_path, content))
    }

    /// Resolve a remote workspace root over SFTP. Fails when the root is not
    /// an absolute directory on the server.
    pub(crate) async fn connect_remote(control: SshControl, root: String) -> anyhow::Result<Self> {
        RemoteFs::connect(control, root).await.map(Self::Remote)
    }

    /// Bootstrap, launch and handshake `cobdeck-server` over SSH, then open
    /// `root` as a server workspace. Mirrors [`Self::connect_remote`] but
    /// delegates filesystem RPCs to the server instead of SFTP.
    pub(crate) async fn connect_server(
        control: SshControl,
        root: String,
        home: String,
        version: String,
        server_binary: &[u8],
        expected_target: Option<ServerTarget>,
    ) -> anyhow::Result<Self> {
        let (fs, _install) = ServerFs::open_via_ssh(
            &control,
            &root,
            &home,
            &version,
            server_binary,
            expected_target,
            ClientIdentity::default(),
        )
        .await?;
        Ok(Self::Server(fs))
    }

    /// Check whether an absolute remote path names a readable file. This runs
    /// on the SSH runtime so the command palette can probe a path outside the
    /// active workspace without blocking the render thread.
    pub(crate) async fn remote_absolute_file_exists(control: SshControl, absolute: &str) -> bool {
        let Ok((parent, name)) = split_remote_absolute(absolute) else {
            return false;
        };
        let Ok(fs) = RemoteFs::connect(control, parent).await else {
            return false;
        };
        matches!(fs.stat(&name).await, Ok(stat) if stat.kind == RemoteKind::File)
    }

    /// Open one explicit remote file outside the active workspace. The
    /// returned backend is rooted at the file's parent, mirroring
    /// [`Self::external_local_file`], so reload and save keep the usual
    /// containment checks.
    pub(crate) async fn external_remote_file(
        control: SshControl,
        absolute: &str,
    ) -> Result<(Self, String, FileContent), FsError> {
        let (parent, name) = split_remote_absolute(absolute)?;
        let fs = RemoteFs::connect(control, parent)
            .await
            .map_err(|error| FsError::Io(format!("{error:#}")))?;
        let root = fs.root().to_string();
        let file = fs.read_file(&name).await.map_err(map_remote_error)?;
        let mut content = content_from_remote(&root, file);
        let canonical = remote_abs_path(&root, &name);
        content.path = canonical.clone();
        content.abs_path = PathBuf::from(canonical);
        content.root = None;
        Ok((Self::Remote(fs), name, content))
    }

    pub(crate) fn is_remote(&self) -> bool {
        matches!(self, Self::Remote(_) | Self::Server(_))
    }

    /// The SFTP filesystem when this backend drives one. Callers that need
    /// SFTP (raw `SshControl`, remote exec) must branch on [`Self::is_remote`]
    /// and check [`Self::server`] separately: a `Server` backend reaches the
    /// host through server RPCs and has no `RemoteFs`. Callers that need
    /// containment must branch on [`Self::is_remote`] first: a remote root is
    /// not a local path.
    pub(crate) fn remote(&self) -> Option<&RemoteFs> {
        match self {
            Self::Local(_) | Self::Server(_) => None,
            Self::Remote(fs) => Some(fs),
        }
    }

    /// The `cobdeck-server` filesystem when this backend drives one.
    pub(crate) fn server(&self) -> Option<&ServerFs> {
        match self {
            Self::Local(_) | Self::Remote(_) => None,
            Self::Server(fs) => Some(fs),
        }
    }

    /// List one directory. Even a local listing runs on the blocking pool:
    /// a large or cold directory on a slow disk would otherwise stall the UI
    /// thread while the FILES tree loads.
    pub(crate) fn list(&self, path: &str, show_hidden: bool) -> FsReply<Listing> {
        match self {
            Self::Local(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                blocking(move || fs.list(&path, show_hidden))
            }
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
            Self::Server(fs) => fs.list(path, show_hidden),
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
            Self::Server(fs) => fs.read_file(path),
        }
    }

    /// Raw bytes and etag for a remote image preview. Local images already
    /// have a readable absolute path and do not use this path.
    pub(crate) fn read_remote_image(&self, path: &str) -> FsReply<RemoteImage> {
        match self {
            Self::Local(_) => FsReply::Ready(Err(FsError::Unsupported(
                "local images are read from their absolute path".to_string(),
            ))),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move {
                    fs.read_file(&path)
                        .await
                        .map(|file| RemoteImage {
                            bytes: file.bytes,
                            etag: file.etag,
                        })
                        .map_err(map_remote_error)
                })
            }
            Self::Server(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move {
                    fs.read_bytes(&path)
                        .resolve()
                        .await
                        .map(|file| RemoteImage {
                            bytes: file.bytes,
                            etag: file.etag,
                        })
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
            Self::Server(fs) => {
                fs.write_file_encoded(path, text, encoding, eol, expected_etag, force)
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
            Self::Server(fs) => fs.stat(path),
        }
    }

    /// Whether an entry exists, without requiring metadata for a missing
    /// destination. Copy naming probes an absent candidate and only needs to
    /// distinguish it from an existing entry.
    pub(crate) fn exists(&self, path: &str) -> FsReply<bool> {
        match self {
            Self::Local(fs) => FsReply::Ready(match fs.stat(path) {
                Ok(_) => Ok(true),
                Err(FsError::NotFound(_)) => Ok(false),
                Err(error) => Err(error),
            }),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move { fs.exists(&path).await.map_err(map_remote_error) })
            }
            Self::Server(fs) => fs.exists(path),
        }
    }

    /// File-name matches for the SEARCH panel. The remote backend compiles the
    /// same `find` pipeline the command palette uses.
    pub(crate) fn find_names(
        &self,
        query: &str,
        options: SearchOptions,
        timeout: Duration,
        cancel: Option<Cancellation>,
    ) -> FsReply<NameSearchResult> {
        match self {
            Self::Local(fs) => {
                let root = fs.root().to_path_buf();
                let mut options = options;
                options.timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
                FsReply::Ready(
                    cob_search::find_files_cancellable(&root, query, &options, cancel.as_ref())
                        .map(|hits| NameSearchResult {
                            hits,
                            truncated: false,
                            timed_out: false,
                        })
                        .map_err(|error| FsError::Io(error.to_string())),
                )
            }
            Self::Remote(fs) => {
                let remote = fs.clone();
                let query = query.to_string();
                let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
                pending(async move {
                    cob_search::validate_remote_query(&query, &options)
                        .map_err(|error| FsError::Io(error.to_string()))?;
                    let mut options = options;
                    options.timeout_ms = timeout_ms;
                    let limit = options.limit.clamp(1, 200);
                    let plan = SearchPlan::new(options, SearchMode::Names { limit });
                    let rules = if plan.options().use_gitignore {
                        match load_remote_ignore_rules(&remote, &plan, timeout, cancel.as_ref())
                            .await?
                        {
                            Some(rules) => rules,
                            None => return Ok(NameSearchResult::default()),
                        }
                    } else {
                        IgnoreRules::new()
                    };
                    let plan = plan.with_extra_exclude_dirs(rules.dir_exclude_names());
                    let command =
                        plan.remote_command(remote.root(), &query, cob_session::posix_quote);
                    let output = remote
                        .control()
                        .exec_cancellable(&command, timeout, 1024 * 1024, cancel_probe(cancel))
                        .await
                        .map_err(|error| FsError::Io(format!("{error:#}")))?;
                    if output.cancelled {
                        return Ok(NameSearchResult::default());
                    }
                    if output.rejected {
                        return Err(FsError::Io(tr("SSH 服务端拒绝了远程搜索请求")));
                    }
                    let (stderr, statuses) = split_remote_status(&output.stderr_text());
                    let name_sigpipe =
                        stage_sigpipe(&statuses, "name-filter") || stage_sigpipe(&statuses, "find");
                    // On timeout the name list has not printed its marker yet;
                    // parse the names that already arrived so a large tree still
                    // shows partial matches instead of an error.
                    let mut stdout = output.stdout_text();
                    if (output.timed_out || output.truncated) && !stdout.contains(MARKER) {
                        stdout = complete_output_lines(stdout);
                        stdout.push_str(MARKER);
                        stdout.push('\n');
                    }
                    let mut parsed = plan
                        .parse_remote(
                            &stdout,
                            &query,
                            ParseCaps {
                                // Keep the full server-side name list before
                                // dropping ignored paths so they cannot crowd
                                // out the visible hits.
                                file_hits: ParseCaps::default().name_lines,
                                ..ParseCaps::default()
                            },
                        )
                        .ok_or_else(|| {
                            FsError::Io(remote_failure_message(&stderr, &tr("远程搜索失败")))
                        })?;
                    if name_search_failure(&statuses, !parsed.files.is_empty()).is_some() {
                        return Err(FsError::Io(remote_failure_message(
                            &stderr,
                            &tr("远程搜索失败"),
                        )));
                    }
                    if !rules.is_empty() {
                        parsed
                            .files
                            .retain(|hit| !rules.is_ignored(&hit.path, false));
                        parsed
                            .contents
                            .retain(|hit| !rules.is_ignored(&hit.path, false));
                    }
                    let over_limit = parsed.files.len() > limit;
                    parsed.files.truncate(limit);
                    let mut result = name_search_result(
                        parsed,
                        output.truncated || name_sigpipe,
                        output.timed_out,
                    );
                    result.truncated |= over_limit;
                    Ok(result)
                })
            }
            Self::Server(fs) => fs.find_names(query, options, timeout, cancel),
        }
    }

    /// Whether a delete can offer undo: the local system trash, or a server
    /// workspace whose host moves entries to its system trash.
    pub(crate) fn can_recycle(&self) -> bool {
        match self {
            Self::Local(fs) => fs.can_recycle(),
            Self::Remote(_) => false,
            Self::Server(_) => true,
        }
    }

    pub(crate) fn create_file(&self, path: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.create_file(path).map(|_| ())),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move { fs.create_file(&path).await.map_err(map_remote_error) })
            }
            Self::Server(fs) => fs.create_file(path),
        }
    }

    pub(crate) fn create_dir(&self, path: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.create_dir(path).map(|_| ())),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move { fs.create_dir(&path).await.map_err(map_remote_error) })
            }
            Self::Server(fs) => fs.create_dir(path),
        }
    }

    pub(crate) fn rename(&self, from: &str, to: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.rename(from, to)),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let from = from.to_string();
                let to = to.to_string();
                pending(async move { fs.rename(&from, &to).await.map_err(map_remote_error) })
            }
            Self::Server(fs) => fs.rename(from, to),
        }
    }

    pub(crate) fn copy(&self, from: &str, to: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.copy(from, to)),
            Self::Remote(fs) => {
                let fs = fs.clone();
                let from = from.to_string();
                let to = to.to_string();
                pending(async move { fs.copy(&from, &to).await.map_err(map_remote_error) })
            }
            Self::Server(fs) => fs.copy(from, to),
        }
    }

    /// Delete one entry, preferring the system trash on a local backend and
    /// the server host's trash on a `Server` backend. SFTP has no trash, so a
    /// remote delete is always permanent and the UI must have asked first.
    pub(crate) fn delete(
        &self,
        path: &str,
        recursive: bool,
        trash: bool,
    ) -> FsReply<DeleteOutcome> {
        match self {
            Self::Local(fs) => {
                let path = path.to_string();
                if trash {
                    if fs.can_recycle() {
                        FsReply::Ready(fs.delete_to_trash(&path))
                    } else {
                        // Never turn a requested recycle into a silent
                        // permanent delete; the caller asks again.
                        FsReply::Ready(Err(FsError::Unsupported(
                            "the system trash is not writable".to_string(),
                        )))
                    }
                } else {
                    FsReply::Ready(
                        fs.delete(&path, recursive)
                            .map(|()| DeleteOutcome::Permanent),
                    )
                }
            }
            Self::Remote(fs) => {
                let fs = fs.clone();
                let path = path.to_string();
                pending(async move {
                    fs.delete(&path, recursive)
                        .await
                        .map(|()| DeleteOutcome::Permanent)
                        .map_err(map_remote_error)
                })
            }
            Self::Server(fs) => fs.delete(path, recursive, trash),
        }
    }

    /// Restore the most recently trashed copy of `path` from the local or
    /// server host's system trash. SFTP has no trash to restore from.
    pub(crate) fn restore_trash(&self, path: &str) -> FsReply<()> {
        match self {
            Self::Local(fs) => FsReply::Ready(fs.restore_from_trash(path)),
            Self::Remote(_) => FsReply::Ready(Err(FsError::Unsupported(
                "a remote delete cannot be undone".to_string(),
            ))),
            Self::Server(fs) => fs.restore_trash(path),
        }
    }

    /// Content search for a remote workspace. The local walker runs on a
    /// background executor in the shell instead, because it is CPU-bound and
    /// `cob-search` owns that loop.
    pub(crate) fn search_content(
        &self,
        query: &str,
        options: SearchOptions,
        timeout: Duration,
        cancel: Option<Cancellation>,
    ) -> FsReply<RemoteContentResult> {
        match self {
            Self::Local(_) => FsReply::Ready(Err(FsError::Unsupported(
                "local content search runs on the background executor".to_string(),
            ))),
            Self::Remote(fs) => {
                let remote = fs.clone();
                let query = query.to_string();
                pending(async move {
                    cob_search::validate_remote_query(&query, &options)
                        .map_err(|error| FsError::Io(error.to_string()))?;
                    let limit = options.limit.clamp(1, 20_000);
                    // When ignored files are filtered on the client, fetch
                    // extra server-side matches so ignored paths cannot fill
                    // the head cap and hide real hits.
                    let scan_limit = if options.use_gitignore {
                        limit.saturating_mul(10).min(20_000)
                    } else {
                        limit
                    };
                    let plan = SearchPlan::new(options, SearchMode::Content { limit: scan_limit });
                    let rules = if plan.options().use_gitignore {
                        match load_remote_ignore_rules(&remote, &plan, timeout, cancel.as_ref())
                            .await?
                        {
                            Some(rules) => rules,
                            None => return Ok(RemoteContentResult::default()),
                        }
                    } else {
                        IgnoreRules::new()
                    };
                    let plan = plan.with_extra_exclude_dirs(rules.dir_exclude_names());
                    let command =
                        plan.remote_command(remote.root(), &query, cob_session::posix_quote);
                    let output = remote
                        .control()
                        .exec_cancellable(&command, timeout, 4 * 1024 * 1024, cancel_probe(cancel))
                        .await
                        .map_err(|error| FsError::Io(format!("{error:#}")))?;
                    if output.cancelled {
                        return Ok(RemoteContentResult::default());
                    }
                    if output.rejected {
                        return Err(FsError::Io(tr("SSH 服务端拒绝了远程搜索请求")));
                    }
                    let (stderr, statuses) = split_remote_status(&output.stderr_text());
                    let include_hidden = plan.options().hidden;
                    let grep_sigpipe = stage_sigpipe(&statuses, "grep");
                    // A timeout or output cap still has useful matches from the
                    // lines that arrived; mirror the local walker and return
                    // them with the cap flag instead of discarding the search.
                    if output.timed_out || output.truncated {
                        let text = complete_output_lines(output.stdout_text());
                        return Ok(remote_content_result(
                            &text,
                            scan_limit,
                            limit,
                            include_hidden,
                            &rules,
                            output.truncated || grep_sigpipe,
                            output.timed_out,
                            &query,
                            plan.options(),
                        ));
                    }
                    if content_search_failure(&statuses).is_some() {
                        return Err(FsError::Io(remote_failure_message(
                            &stderr,
                            &tr("远程内容搜索失败"),
                        )));
                    }
                    // grep exits 1 for "no matches", which is a valid empty
                    // result; anything else is a real failure. Status tags
                    // cover the pipeline case, where the shell only reports
                    // `head`'s exit status.
                    if statuses.is_empty() && !matches!(output.exit_status, Some(0) | Some(1)) {
                        return Err(FsError::Io(remote_failure_message(
                            &stderr,
                            &tr("远程内容搜索失败"),
                        )));
                    }
                    let text = output.stdout_text();
                    Ok(remote_content_result(
                        &text,
                        scan_limit,
                        limit,
                        include_hidden,
                        &rules,
                        grep_sigpipe,
                        false,
                        &query,
                        plan.options(),
                    ))
                })
            }
            Self::Server(fs) => fs.search_content(query, options, timeout, cancel),
        }
    }
}

/// Upper bound for the ignore-file discovery phase before the search itself
/// starts. A slow link must not turn `.gitignore` loading into a second full
/// search timeout; whatever rules arrived so far are still used.
const REMOTE_IGNORE_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

enum Guarded<T> {
    Done(T),
    Cancelled,
    TimedOut,
}

/// Await one remote future while honoring a deadline and the search's
/// cooperative cancellation. Polling cancellation keeps the wait at most one
/// interval, so a stalled SFTP read cannot outlive the Cancel button.
async fn guarded_remote<T, F>(
    future: F,
    deadline: tokio::time::Instant,
    cancel: Option<&Cancellation>,
) -> Guarded<T>
where
    F: std::future::Future<Output = T>,
{
    tokio::pin!(future);
    loop {
        if cancel.is_some_and(Cancellation::is_cancelled) {
            return Guarded::Cancelled;
        }
        if cancel.is_some() {
            tokio::select! {
                result = &mut future => return Guarded::Done(result),
                _ = tokio::time::sleep_until(deadline) => return Guarded::TimedOut,
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        } else {
            tokio::select! {
                result = &mut future => return Guarded::Done(result),
                _ = tokio::time::sleep_until(deadline) => return Guarded::TimedOut,
            }
        }
    }
}

/// Fetch the workspace's ignore files over SFTP and compile them for
/// client-side filtering. Returns `None` when the cancellation probe fired
/// while listing ignore files.
async fn load_remote_ignore_rules(
    remote: &RemoteFs,
    plan: &SearchPlan,
    timeout: Duration,
    cancel: Option<&Cancellation>,
) -> Result<Option<IgnoreRules>, FsError> {
    let mut rules = IgnoreRules::new();
    let deadline = tokio::time::Instant::now() + timeout.min(REMOTE_IGNORE_DISCOVERY_TIMEOUT);
    match guarded_remote(remote.read_file(".git/info/exclude"), deadline, cancel).await {
        Guarded::Done(Ok(exclude)) => {
            rules.add_file(".git/info/exclude", &exclude.text);
        }
        Guarded::Done(Err(error)) => {
            log::debug!("cannot read remote .git/info/exclude: {error}");
        }
        Guarded::Cancelled => return Ok(None),
        Guarded::TimedOut => {
            log::debug!("remote ignore discovery timed out reading .git/info/exclude");
            return Ok(Some(rules));
        }
    }
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return Ok(Some(rules));
    }
    let command = plan.ignore_files_command(remote.root(), cob_session::posix_quote);
    let output = match remote
        .control()
        .exec_cancellable(
            &command,
            remaining,
            512 * 1024,
            cancel_probe(cancel.cloned()),
        )
        .await
    {
        Ok(output) => output,
        Err(error) => {
            log::debug!("remote ignore discovery failed: {error:#}");
            return Ok(Some(rules));
        }
    };
    if output.cancelled {
        return Ok(None);
    }
    if output.rejected {
        return Err(FsError::Io(tr("SSH 服务端拒绝了远程搜索请求")));
    }
    let text = if output.timed_out || output.truncated {
        complete_output_lines(output.stdout_text())
    } else {
        output.stdout_text()
    };
    let mut paths: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| line.trim_start_matches("./").to_string())
        .collect();
    // Parent rules must be added before nested ones so ignore files inside an
    // ignored directory can be skipped.
    paths.sort_by(|left, right| {
        let left_depth = left.matches('/').count();
        let right_depth = right.matches('/').count();
        left_depth.cmp(&right_depth).then_with(|| left.cmp(right))
    });
    paths.dedup();
    if output.timed_out || output.truncated {
        log::debug!("remote ignore discovery was cut off; using partial ignore rules");
    }
    if paths.len() > IGNORE_FILE_LIMIT {
        paths.truncate(IGNORE_FILE_LIMIT);
        log::debug!(
            "remote ignore discovery hit the {IGNORE_FILE_LIMIT}-file cap; later ignore files were skipped"
        );
    }
    for path in paths {
        if tokio::time::Instant::now() >= deadline {
            log::debug!("remote ignore discovery timed out before reading {path}");
            break;
        }
        match guarded_remote(remote.read_file(&path), deadline, cancel).await {
            Guarded::Done(Ok(file)) => {
                rules.add_file(&path, &file.text);
            }
            Guarded::Done(Err(error)) => {
                log::debug!("cannot read remote ignore file {path}: {error}");
            }
            Guarded::Cancelled => return Ok(None),
            Guarded::TimedOut => {
                log::debug!("remote ignore discovery timed out reading {path}");
                break;
            }
        }
    }
    Ok(Some(rules))
}

/// Parse grep output, drop ignored hits, and cap the result to `limit`. The
/// parser asks for one extra line so an exact fit is not mistaken for a
/// truncated result.
#[allow(clippy::too_many_arguments)]
fn remote_content_result(
    text: &str,
    scan_limit: usize,
    limit: usize,
    include_hidden: bool,
    rules: &IgnoreRules,
    output_truncated: bool,
    timed_out: bool,
    query: &str,
    options: &SearchOptions,
) -> RemoteContentResult {
    let mut hits = parse_grep_lines(
        text,
        scan_limit.saturating_add(1),
        include_hidden,
        query,
        options,
    );
    let raw_truncated = hits.len() > scan_limit;
    if !rules.is_empty() {
        hits.retain(|hit| !rules.is_ignored(&hit.path, false));
    }
    let truncated = output_truncated || raw_truncated || hits.len() > limit;
    hits.truncate(limit);
    RemoteContentResult {
        files: group_remote_hits(&hits),
        truncated,
        timed_out,
    }
}

fn stage_sigpipe(statuses: &[RemoteStageStatus], stage: &str) -> bool {
    statuses
        .iter()
        .any(|status| status.stage == stage && status.code == SIGPIPE_EXIT)
}

/// Whether the tagged pipeline stages reported a real failure. A nonzero grep
/// status beyond "no matches" (1) and SIGPIPE (141, the cap was reached) is an
/// error; a nonzero `cd` status means the workspace root was unreachable.
fn content_search_failure(statuses: &[RemoteStageStatus]) -> Option<&RemoteStageStatus> {
    statuses.iter().find(|status| match status.stage.as_str() {
        "cd" => true,
        "grep" => status.code != 0 && status.code != 1 && status.code != SIGPIPE_EXIT,
        _ => false,
    })
}

fn name_search_failure(
    statuses: &[RemoteStageStatus],
    files_found: bool,
) -> Option<&RemoteStageStatus> {
    statuses.iter().find(|status| match status.stage.as_str() {
        "cd" => true,
        "name-filter" => status.code != 0 && status.code != 1 && status.code != SIGPIPE_EXIT,
        // `find` returns 1 after permission errors even when other files were
        // listed; only fail when nothing usable came back or the command
        // itself could not run. SIGPIPE means `head` hit the cap and closed
        // the pipe, which is a truncated success.
        "find" => {
            status.code != 0 && status.code != SIGPIPE_EXIT && (status.code > 1 || !files_found)
        }
        _ => false,
    })
}

fn remote_failure_message(stderr: &str, fallback: &str) -> String {
    if stderr.trim().is_empty() {
        fallback.to_string()
    } else {
        stderr.trim().to_string()
    }
}

/// Map the shell's cooperative cancellation into the SSH exec probe.
fn cancel_probe(cancel: Option<Cancellation>) -> Option<cob_ssh::ExecCancel> {
    cancel.map(|cancel| Arc::new(move || cancel.is_cancelled()) as cob_ssh::ExecCancel)
}

/// Drop an incomplete trailing line left by a timeout or output cap.
fn complete_output_lines(text: String) -> String {
    if text.is_empty() || text.ends_with('\n') {
        return text;
    }
    let keep = text.rfind('\n').map_or(0, |index| index + 1);
    text[..keep].to_string()
}

fn name_search_result(
    parsed: RemoteSearchOutput,
    output_truncated: bool,
    timed_out: bool,
) -> NameSearchResult {
    let hits = parsed
        .files
        .into_iter()
        .map(|hit| FindHit {
            path: hit.path,
            name: hit.name,
            kind: EntryKind::File,
            score: 0,
        })
        .collect();
    NameSearchResult {
        hits,
        truncated: output_truncated || parsed.truncated,
        timed_out,
    }
}

/// Run one synchronous local operation on the blocking pool.
fn blocking<T, F>(work: F) -> FsReply<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, FsError> + Send + 'static,
{
    let (tx, rx) = async_channel::bounded(1);
    let _ = runtime::runtime().spawn_blocking(move || {
        let _ = tx.send_blocking(work());
    });
    FsReply::Pending(rx)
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

/// Split a normalized absolute remote file path into its parent directory and
/// final name.
fn split_remote_absolute(path: &str) -> Result<(String, String), FsError> {
    if !path.starts_with('/')
        || path.ends_with('/')
        || path.contains('\0')
        || path.chars().any(char::is_control)
    {
        return Err(FsError::BadPath(path.to_string()));
    }
    let (parent, name) = path
        .rsplit_once('/')
        .ok_or_else(|| FsError::BadPath(path.to_string()))?;
    if name.is_empty() || name == "." || name == ".." {
        return Err(FsError::BadPath(path.to_string()));
    }
    let parent = if parent.is_empty() {
        "/".to_string()
    } else {
        parent.to_string()
    };
    Ok((parent, name.to_string()))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use cob_server_protocol::{
        ClientMessage, ErrorCode, FileBytes as ProtocolFileBytes, FileEntry as ProtocolFileEntry,
        FileKind, FilePathParams, METHOD_FILES_READ_BYTES, METHOD_FILES_RESTORE_TRASH,
        METHOD_FILES_STAT, METHOD_WORKSPACE_OPEN, OpenWorkspaceParams, OperationResult,
        PROTOCOL_VERSION, PlatformInfo, ProtocolError, RestoreTrashParams, ServerMessage,
        WorkspaceInfo, decode, encode, encode_file_bytes,
    };
    use serde_json::Value;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "cobdeck-backend-{name}-{}-{nanos}",
            std::process::id(),
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn an_external_file_keeps_save_and_reload_inside_its_parent() {
        let root = temp_dir("external-file");
        let file = root.join("outside.txt");
        std::fs::write(&file, "before\n").unwrap();

        let (backend, backend_path, content) = Backend::external_local_file(&file).unwrap();
        assert_eq!(backend_path, "outside.txt");
        assert_eq!(content.text, "before\n");
        assert_eq!(
            content.path,
            std::fs::canonicalize(&file).unwrap().display().to_string()
        );

        let result = match backend.write_file_encoded(
            &backend_path,
            "after\n",
            content.encoding,
            content.eol,
            Some(&content.etag),
            false,
        ) {
            FsReply::Ready(result) => result,
            FsReply::Pending(_) => panic!("a local write must complete synchronously"),
        };
        assert!(result.is_ok());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "after\n");

        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn exists_distinguishes_present_and_missing_local_entries() {
        let root = temp_dir("exists");
        std::fs::write(root.join("present.txt"), "present\n").unwrap();
        let backend = Backend::local(&root).unwrap();

        let present = match backend.exists("present.txt") {
            FsReply::Ready(result) => result.unwrap(),
            FsReply::Pending(_) => panic!("a local existence check must complete synchronously"),
        };
        let missing = match backend.exists("missing.txt") {
            FsReply::Ready(result) => result.unwrap(),
            FsReply::Pending(_) => panic!("a local existence check must complete synchronously"),
        };
        assert!(present);
        assert!(!missing);

        std::fs::remove_file(root.join("present.txt")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn a_partial_trailing_line_is_dropped_from_interrupted_output() {
        assert_eq!(
            complete_output_lines("./a.rs:1:hit\n".to_string()),
            "./a.rs:1:hit\n"
        );
        assert_eq!(
            complete_output_lines("./a.rs:1:hit\n./b.rs:2:par".to_string()),
            "./a.rs:1:hit\n"
        );
        assert_eq!(complete_output_lines("partial".to_string()), "");
    }

    #[test]
    fn interrupted_name_results_preserve_cap_and_timeout_flags() {
        let parsed = RemoteSearchOutput {
            files: vec![cob_search::plan::RemoteFileHit {
                path: "src/main.rs".to_string(),
                name: "main.rs".to_string(),
            }],
            ..RemoteSearchOutput::default()
        };

        let capped = name_search_result(parsed.clone(), true, false);
        assert!(capped.truncated);
        assert!(!capped.timed_out);
        assert_eq!(capped.hits[0].path, "src/main.rs");

        let parsed_capped = name_search_result(
            RemoteSearchOutput {
                truncated: true,
                ..parsed.clone()
            },
            false,
            false,
        );
        assert!(parsed_capped.truncated);

        let timed_out = name_search_result(parsed, false, true);
        assert!(!timed_out.truncated);
        assert!(timed_out.timed_out);
    }

    #[test]
    fn remote_content_filters_gitignored_hits_before_applying_the_cap() {
        let mut rules = IgnoreRules::new();
        rules.add_file(".gitignore", "debug.log\n");
        let options = SearchOptions::default();
        let output = "./keep.txt:1:hit\n./debug.log:2:hit\n";
        let result =
            remote_content_result(output, 20, 10, true, &rules, false, false, "hit", &options);
        assert_eq!(result.files.len(), 1);
        assert_eq!(result.files[0].path, "keep.txt");
        assert!(!result.truncated);

        // Exactly at the visible cap is not a truncation.
        let exact =
            remote_content_result(output, 20, 1, true, &rules, false, false, "hit", &options);
        assert_eq!(exact.files.len(), 1);
        assert!(!exact.truncated);

        let more = "./keep.txt:1:hit\n./other.txt:2:hit\n";
        let capped =
            remote_content_result(more, 20, 1, true, &rules, false, false, "hit", &options);
        assert_eq!(capped.files.len(), 1);
        assert!(capped.truncated);
    }

    #[test]
    fn tagged_pipeline_failures_are_distinguished_from_empty_results() {
        let (_, statuses) = split_remote_status("__COBDECK_EXIT__ grep 2\n");
        assert!(content_search_failure(&statuses).is_some());

        let (_, statuses) = split_remote_status("__COBDECK_EXIT__ grep 1\n");
        assert!(content_search_failure(&statuses).is_none());

        // SIGPIPE means `head` hit the cap: a truncated success.
        let (_, statuses) = split_remote_status("__COBDECK_EXIT__ grep 141\n");
        assert!(content_search_failure(&statuses).is_none());
        assert!(stage_sigpipe(&statuses, "grep"));

        let (_, statuses) = split_remote_status("__COBDECK_EXIT__ cd 1\n");
        assert!(content_search_failure(&statuses).is_some());

        let (_, statuses) = split_remote_status("__COBDECK_EXIT__ find 127\n");
        assert!(name_search_failure(&statuses, false).is_some());
        assert!(name_search_failure(&statuses, true).is_some());

        let (_, statuses) = split_remote_status("__COBDECK_EXIT__ find 1\n");
        assert!(name_search_failure(&statuses, false).is_some());
        assert!(name_search_failure(&statuses, true).is_none());

        let (_, statuses) = split_remote_status("__COBDECK_EXIT__ find 141\n");
        assert!(name_search_failure(&statuses, false).is_none());
        assert!(name_search_failure(&statuses, true).is_none());
    }

    #[test]
    fn absolute_remote_paths_split_into_parent_and_name() {
        assert_eq!(
            split_remote_absolute("/srv/app/main.rs").unwrap(),
            ("/srv/app".to_string(), "main.rs".to_string())
        );
        assert_eq!(
            split_remote_absolute("/main.rs").unwrap(),
            ("/".to_string(), "main.rs".to_string())
        );
        assert!(split_remote_absolute("relative.txt").is_err());
        assert!(split_remote_absolute("/srv/app/").is_err());
    }

    const SERVER_WS: &str = "ws-backend";
    const SERVER_ROOT: &str = "/srv/project";

    async fn read_frame<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Option<Vec<u8>> {
        let mut frame = Vec::new();
        let read = reader.read_until(b'\n', &mut frame).await.unwrap();
        if read == 0 {
            return None;
        }
        while matches!(frame.last(), Some(b'\n' | b'\r')) {
            frame.pop();
        }
        Some(frame)
    }

    async fn write_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, message: &ServerMessage) {
        let mut bytes = encode(message).unwrap();
        bytes.push(b'\n');
        writer.write_all(&bytes).await.unwrap();
        writer.flush().await.unwrap();
    }

    async fn scripted_backend_server(
        stream: DuplexStream,
        requests: Arc<Mutex<Vec<(String, Value)>>>,
    ) {
        let (read_half, mut write_half) = tokio::io::split(stream);
        let mut reader = BufReader::new(read_half);
        let hello = read_frame(&mut reader).await.expect("hello frame");
        match decode::<ClientMessage>(&hello).unwrap() {
            ClientMessage::Hello {
                protocol_version, ..
            } => assert_eq!(protocol_version, PROTOCOL_VERSION),
            other => panic!("expected Hello, got {other:?}"),
        }
        write_frame(
            &mut write_half,
            &ServerMessage::Welcome {
                protocol_version: PROTOCOL_VERSION,
                server_version: "0.2.4".into(),
                platform: PlatformInfo {
                    os: "linux".into(),
                    arch: "x86_64".into(),
                },
                capabilities: vec!["files".into(), "workspace".into()],
                heartbeat_interval_ms: 15_000,
            },
        )
        .await;
        while let Some(frame) = read_frame(&mut reader).await {
            match decode::<ClientMessage>(&frame).unwrap() {
                ClientMessage::Request { id, method, params } => {
                    requests
                        .lock()
                        .unwrap()
                        .push((method.clone(), params.clone()));
                    let reply = match method.as_str() {
                        METHOD_WORKSPACE_OPEN => {
                            let params: OpenWorkspaceParams =
                                serde_json::from_value(params).unwrap();
                            assert_eq!(params.root, SERVER_ROOT);
                            ServerMessage::response_ok(
                                id,
                                serde_json::to_value(WorkspaceInfo {
                                    id: SERVER_WS.into(),
                                    root: SERVER_ROOT.into(),
                                    name: "project".into(),
                                    generation: 1,
                                })
                                .unwrap(),
                            )
                        }
                        METHOD_FILES_STAT => {
                            let params: FilePathParams = serde_json::from_value(params).unwrap();
                            assert_eq!(params.workspace_id, SERVER_WS);
                            if params.path == "missing.txt" {
                                ServerMessage::response_err(
                                    id,
                                    ProtocolError::new(
                                        ErrorCode::NotFound,
                                        "not found: missing.txt",
                                    ),
                                )
                            } else {
                                ServerMessage::response_ok(
                                    id,
                                    serde_json::to_value(ProtocolFileEntry {
                                        name: "note.txt".into(),
                                        path: params.path,
                                        kind: FileKind::File,
                                        size: Some(5),
                                        mtime: Some(7),
                                        has_children: false,
                                    })
                                    .unwrap(),
                                )
                            }
                        }
                        METHOD_FILES_READ_BYTES => {
                            let params: FilePathParams = serde_json::from_value(params).unwrap();
                            assert_eq!(params.workspace_id, SERVER_WS);
                            ServerMessage::response_ok(
                                id,
                                serde_json::to_value(ProtocolFileBytes {
                                    workspace_id: params.workspace_id,
                                    path: params.path,
                                    etag: "image-etag".into(),
                                    mtime: 42,
                                    size: 4,
                                    data: encode_file_bytes(b"\x89PNG"),
                                })
                                .unwrap(),
                            )
                        }
                        METHOD_FILES_RESTORE_TRASH => {
                            let params: RestoreTrashParams =
                                serde_json::from_value(params).unwrap();
                            assert_eq!(params.workspace_id, SERVER_WS);
                            ServerMessage::response_ok(
                                id,
                                serde_json::to_value(OperationResult::ok()).unwrap(),
                            )
                        }
                        _ => ServerMessage::response_err(
                            id,
                            ProtocolError::new(
                                ErrorCode::UnknownMethod,
                                format!("unknown method {method}"),
                            ),
                        ),
                    };
                    write_frame(&mut write_half, &reply).await;
                }
                ClientMessage::Ping { id } => {
                    write_frame(&mut write_half, &ServerMessage::Pong { id }).await;
                }
                ClientMessage::Pong { .. } | ClientMessage::Cancel { .. } => {}
                ClientMessage::Goodbye => break,
                ClientMessage::Hello { .. } => panic!("duplicate hello"),
            }
        }
    }

    async fn open_backend_server() -> (Backend, Arc<Mutex<Vec<(String, Value)>>>) {
        use cob_server_client::Client;

        let (client_side, server_side) = tokio::io::duplex(64 * 1024);
        let requests = Arc::new(Mutex::new(Vec::new()));
        tokio::spawn(scripted_backend_server(server_side, requests.clone()));
        let (client, welcome) = Client::connect(client_side, ClientIdentity::default())
            .await
            .unwrap();
        assert_eq!(welcome.protocol_version, PROTOCOL_VERSION);
        let fs = ServerFs::open(Arc::new(client), SERVER_ROOT).await.unwrap();
        (Backend::Server(fs), requests)
    }

    #[tokio::test]
    async fn server_backend_is_remote_and_uses_server_trash() {
        let (backend, requests) = open_backend_server().await;
        assert!(backend.is_remote());
        assert!(backend.remote().is_none());
        assert!(backend.server().is_some());
        assert!(backend.can_recycle());

        backend.restore_trash("note.txt").resolve().await.unwrap();

        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].0, METHOD_WORKSPACE_OPEN);
        assert_eq!(recorded[1].0, METHOD_FILES_RESTORE_TRASH);
        let params: RestoreTrashParams = serde_json::from_value(recorded[1].1.clone()).unwrap();
        assert_eq!(params.workspace_id, SERVER_WS);
        assert_eq!(params.path, "note.txt");
    }

    #[tokio::test]
    async fn server_backend_forwards_exists_and_image_bytes() {
        let (backend, requests) = open_backend_server().await;
        assert!(backend.exists("note.txt").resolve().await.unwrap());
        assert!(!backend.exists("missing.txt").resolve().await.unwrap());

        let image = backend
            .read_remote_image("preview.bin")
            .resolve()
            .await
            .unwrap();
        assert_eq!(image.bytes, b"\x89PNG");
        assert_eq!(image.etag, "image-etag");

        let recorded = requests.lock().unwrap();
        let stat_paths: Vec<String> = recorded
            .iter()
            .filter(|(method, _)| method == METHOD_FILES_STAT)
            .map(|(_, params)| {
                serde_json::from_value::<FilePathParams>(params.clone())
                    .unwrap()
                    .path
            })
            .collect();
        assert_eq!(
            stat_paths,
            vec!["note.txt".to_string(), "missing.txt".to_string()]
        );
        let bytes_params = recorded
            .iter()
            .find(|(method, _)| method == METHOD_FILES_READ_BYTES)
            .map(|(_, params)| serde_json::from_value::<FilePathParams>(params.clone()).unwrap())
            .expect("read_bytes request");
        assert_eq!(bytes_params.workspace_id, SERVER_WS);
        assert_eq!(bytes_params.path, "preview.bin");
    }
}
