//! Workspace runtime, shared file watcher and RPC dispatch.
//!
//! Each opened workspace owns one `cob-fs` root, one `notify` watcher and one
//! monotonic event log. The watcher debounces filesystem bursts into change
//! batches that bump the workspace generation and fan out `files.changed` (and
//! `git.changed`) events. Files and Git share that single change source.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use cob_fs::LocalFs;
use cob_search::SearchIndex;
use cob_server_protocol::{
    CloseWorkspaceParams, CloseWorkspaceResult, CreateFileParams, DeleteFileParams,
    DownloadBeginParams, DownloadCancelParams, DownloadChunkParams, DownloadEventState,
    DownloadFinishParams, DownloadProgressEvent, DownloadStatusParams, ErrorCode,
    EventsSinceParams, EventsSinceResult, FilePathParams as FilePathParamsAlias,
    FilesChangedPayload, FilesFindParams, FilesSearchParams, GitBranchDeleteParams,
    GitBranchParams, GitBranchesParams, GitChangedPayload, GitCommitParams, GitDiffParams,
    GitDiscardParams, GitLogParams, GitPathsParams, GitPushParams, GitShowParams, GitStatusParams,
    GitStatusResult, HostDirResult, HostPathParams, ListFilesParams, ListWorkspacesResult,
    METHOD_AGENT_DISCOVER, METHOD_EVENTS_SINCE, METHOD_FILES_COPY, METHOD_FILES_CREATE,
    METHOD_FILES_DELETE, METHOD_FILES_DOWNLOAD_BEGIN, METHOD_FILES_DOWNLOAD_CANCEL,
    METHOD_FILES_DOWNLOAD_CHUNK, METHOD_FILES_DOWNLOAD_FINISH, METHOD_FILES_DOWNLOAD_STATUS,
    METHOD_FILES_FIND, METHOD_FILES_LIST, METHOD_FILES_READ, METHOD_FILES_READ_BYTES,
    METHOD_FILES_RENAME, METHOD_FILES_RESTORE_TRASH, METHOD_FILES_SEARCH, METHOD_FILES_STAT,
    METHOD_FILES_UPLOAD_BEGIN, METHOD_FILES_UPLOAD_CANCEL, METHOD_FILES_UPLOAD_CHUNK,
    METHOD_FILES_UPLOAD_FINISH, METHOD_FILES_UPLOAD_STATUS, METHOD_FILES_WRITE,
    METHOD_GIT_BRANCH_CREATE, METHOD_GIT_BRANCH_DELETE, METHOD_GIT_BRANCH_SWITCH,
    METHOD_GIT_BRANCHES, METHOD_GIT_CHERRY_PICK, METHOD_GIT_COMMIT, METHOD_GIT_DIFF,
    METHOD_GIT_DISCARD, METHOD_GIT_LOG, METHOD_GIT_MERGE, METHOD_GIT_PUSH, METHOD_GIT_REBASE,
    METHOD_GIT_SHOW, METHOD_GIT_STAGE, METHOD_GIT_STATUS, METHOD_GIT_UNSTAGE,
    METHOD_HOST_CANONICAL_DIR, METHOD_HOST_INFO, METHOD_HOST_LIST_DIRS, METHOD_WORKSPACE_CLOSE,
    METHOD_WORKSPACE_LIST, METHOD_WORKSPACE_OPEN, OpenWorkspaceParams, OperationResult,
    ProtocolError, RestoreTrashParams, TOPIC_FILES_CHANGED, TOPIC_FILES_DOWNLOAD_PROGRESS,
    TOPIC_FILES_UPLOAD_PROGRESS, TOPIC_GIT_CHANGED, TransferFileParams, UploadBeginParams,
    UploadCancelParams, UploadChunkParams, UploadEventState, UploadFinishParams,
    UploadProgressEvent, UploadStatusParams, WorkspaceInfo, WriteFileParams,
};
use notify::{RecursiveMode, Watcher};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

#[path = "lifecycle.rs"]
mod lifecycle;
use crate::agents::AgentHost;
use crate::error::CoreError;
use crate::manager::{SessionState, now, terminal_ids};
use crate::search::CancelSignal;
use crate::sessions::SessionHost;
use crate::{files, git, host, search, transfer};
use cob_server_protocol::{
    METHOD_TREE_ATTACH, METHOD_TREE_DETACH, METHOD_TREE_RETENTION, METHOD_TREE_UPDATE,
    SessionSnapshot, TreeAttach, TreeRetention, TreeUpdate,
};

/// Maximum number of events retained per workspace for `events.since`.
pub const EVENT_LOG_LIMIT: usize = 256;
// File-only workloads can borrow the entire log until other topics need space.
const FILE_CHANGE_SOFT_LIMIT: usize = EVENT_LOG_LIMIT * 7 / 8;
/// Default maximum number of transfer `progress` snapshots
/// (`files.upload.progress` and `files.download.progress` together) retained
/// in one workspace event log for `events.since` replay. Retained snapshots are
/// also coalesced to one per active transfer, so this quota bounds progress
/// entries left behind by unusual event streams. Override with
/// [`Core::with_transfer_progress_log_limit`].
pub const TRANSFER_PROGRESS_LOG_LIMIT: usize = 32;
/// Default maximum number of transfer lifecycle events (`started`, `completed`
/// and `cancelled` for uploads and downloads together) retained in one
/// workspace event log for `events.since` replay. Lifecycle events are never
/// coalesced, so this quota bounds them independently from retained progress
/// snapshots and non-transfer events. Override with
/// [`Core::with_transfer_lifecycle_log_limit`].
pub const TRANSFER_LIFECYCLE_LOG_LIMIT: usize = 64;
/// Maximum number of live events queued for one connection before older
/// events are dropped and a lag notice is recorded.
pub const EVENT_QUEUE_LIMIT: usize = 256;
/// Minimum interval between `files.upload.progress` progress events for one
/// upload session. The first advancing chunk emits immediately; later progress
/// events wait until this interval elapsed. Terminal events (`started`,
/// `completed`, `cancelled`) are never throttled.
pub const UPLOAD_PROGRESS_EVENT_INTERVAL: Duration = Duration::from_millis(100);
/// Minimum interval between `files.download.progress` progress events for one
/// download session. The first advancing chunk emits immediately; later
/// progress events wait until this interval elapsed. Terminal events are never
/// throttled.
pub const DOWNLOAD_PROGRESS_EVENT_INTERVAL: Duration = Duration::from_millis(100);
/// Quiet window used to merge one filesystem burst into a single batch.
const WATCH_QUIET_DURATION: Duration = Duration::from_millis(350);
/// Limit coalescing latency even when the receiver never runs out of events.
const WATCH_MAX_WAIT: Duration = Duration::from_secs(1);
/// How long an immediate `git.changed` event suppresses a following
/// metadata-only watcher `git.changed` duplicate.
const GIT_EVENT_DEDUPE_WINDOW: Duration = Duration::from_secs(10);
/// Cap on distinct paths collected from one burst before signalling overflow.
const MAX_WATCH_PATHS: usize = 4096;
/// Number of completed idempotent mutation results retained for retries.
const IDEMPOTENCY_CACHE_LIMIT: usize = 256;
/// RPCs whose successful result can be replayed for a repeated idempotency key.
const IDEMPOTENT_FILE_METHODS: &[&str] = &[
    METHOD_FILES_WRITE,
    METHOD_FILES_CREATE,
    METHOD_FILES_RENAME,
    METHOD_FILES_COPY,
    METHOD_FILES_DELETE,
    METHOD_FILES_UPLOAD_BEGIN,
    METHOD_FILES_UPLOAD_CHUNK,
    METHOD_FILES_UPLOAD_FINISH,
];
const GIT_WRITES: &[&str] = &[
    cob_server_protocol::METHOD_GIT_WORKTREE_CREATE,
    cob_server_protocol::METHOD_GIT_ACTION,
    METHOD_GIT_STAGE,
    METHOD_GIT_UNSTAGE,
    METHOD_GIT_DISCARD,
    METHOD_GIT_MERGE,
    METHOD_GIT_REBASE,
    METHOD_GIT_CHERRY_PICK,
    cob_server_protocol::METHOD_GIT_REVERT,
    METHOD_GIT_COMMIT,
    METHOD_GIT_PUSH,
    METHOD_GIT_BRANCH_CREATE,
    METHOD_GIT_BRANCH_SWITCH,
    METHOD_GIT_BRANCH_DELETE,
];

/// Event pushed by the core to transports for live subscribers.
#[derive(Clone, Debug, PartialEq)]
pub struct CoreEvent {
    pub workspace_id: String,
    pub record: RecordPayload,
}

/// One event record with a typed JSON payload.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordPayload {
    pub topic: String,
    pub seq: u64,
    pub payload: Value,
}

/// One per private user endpoint. Only the default session is routable in v1.
pub struct SessionManager {
    default: Session,
}

struct Session {
    state: Mutex<SessionState>,
    inner: Mutex<Inner>,
    terminals: SessionHost,
}

pub struct Core {
    role: cob_server_protocol::RuntimeRole,
    pushes: crate::push::History,
    git_queue: Mutex<GitQueue>,
    keyed_git: Mutex<()>,
    keyed_files: Mutex<()>,
    manager: SessionManager,
    broadcast: Arc<Broadcast>,
    transfers: Mutex<transfer::Transfers>,
    idempotency: Mutex<IdempotencyCache>,
    upload_progress_interval: Duration,
    download_progress_interval: Duration,
    transfer_progress_log_limit: usize,
    transfer_lifecycle_log_limit: usize,
    transfer_idle_timeout: Duration,
    host_home: Option<PathBuf>,
}

#[derive(Default)]
struct IdempotencyCache {
    entries: VecDeque<IdempotencyEntry>,
}

struct IdempotencyEntry {
    method: String,
    key: String,
    fingerprint: String,
    result: Value,
}

struct Inner {
    workspaces: Vec<Workspace>,
    next_id: u64,
    /// Serializes Git write operations per repository git directory.
    git_locks: HashMap<PathBuf, Arc<Mutex<()>>>,
}

type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// Live event stream for one connection. The queue is bounded: when a slow
/// consumer lets it fill, further events are dropped and counted per workspace
/// so the next drain can report a lag notice instead of growing without bound.
pub struct EventStream {
    state: Arc<Mutex<StreamState>>,
}

/// Result of draining a live event stream.
#[derive(Debug, Default)]
pub struct EventDrain {
    /// Queued events in publication order.
    pub events: Vec<CoreEvent>,
    /// Per-workspace notice about events dropped since the last drain.
    pub lagged: Vec<LaggedEvents>,
}

/// How many events were dropped for one workspace while its stream was full.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaggedEvents {
    pub workspace_id: String,
    pub dropped: u64,
    /// Sequence of the newest dropped event.
    pub seq: u64,
}

#[derive(Default)]
struct StreamState {
    queue: VecDeque<CoreEvent>,
    lagged: BTreeMap<String, LaggedState>,
}

impl StreamState {
    /// Queue one live event. A newer unread `progress` snapshot for the same
    /// upload replaces the queued one in place and moves to the back so the
    /// queue keeps ascending sequence order and slow consumers do not
    /// accumulate intermediate upload snapshots.
    fn push(&mut self, event: CoreEvent) {
        if let Some(key) = progress_coalesce_key(&event)
            && let Some(index) = self
                .queue
                .iter()
                .position(|queued| progress_coalesce_key(queued) == Some(key))
        {
            self.queue.remove(index);
            self.queue.push_back(event);
            return;
        }
        if self.queue.len() < EVENT_QUEUE_LIMIT {
            self.queue.push_back(event);
            return;
        }
        let lag = self
            .lagged
            .entry(event.workspace_id.clone())
            .or_insert(LaggedState { dropped: 0, seq: 0 });
        lag.dropped += 1;
        lag.seq = event.record.seq;
    }
}

/// Extract `(state, transfer_id)` from an upload or download transfer event
/// payload.
fn transfer_event_identity<'a>(topic: &str, payload: &'a Value) -> Option<(&'a str, &'a str)> {
    let id_field = match topic {
        TOPIC_FILES_UPLOAD_PROGRESS => "upload_id",
        TOPIC_FILES_DOWNLOAD_PROGRESS => "download_id",
        _ => return None,
    };
    let state = payload.get("state")?.as_str()?;
    let transfer_id = payload.get(id_field)?.as_str()?;
    Some((state, transfer_id))
}

/// Key under which an unread queued transfer `progress` snapshot may be
/// coalesced. Only events whose serialized state is `progress` participate;
/// lifecycle events are always delivered individually.
fn progress_coalesce_key(event: &CoreEvent) -> Option<(&str, &str, &str)> {
    let (state, transfer_id) = transfer_event_identity(&event.record.topic, &event.record.payload)?;
    if state != "progress" {
        return None;
    }
    Some((
        event.workspace_id.as_str(),
        event.record.topic.as_str(),
        transfer_id,
    ))
}

fn is_retained_progress(record: &RecordPayload) -> bool {
    matches!(
        transfer_event_identity(&record.topic, &record.payload),
        Some(("progress", _))
    )
}

fn is_retained_progress_for(record: &RecordPayload, topic: &str, transfer_id: &str) -> bool {
    record.topic == topic
        && matches!(
            transfer_event_identity(&record.topic, &record.payload),
            Some(("progress", id)) if id == transfer_id
        )
}

fn is_retained_lifecycle(record: &RecordPayload) -> bool {
    matches!(
        transfer_event_identity(&record.topic, &record.payload),
        Some((state, _)) if state != "progress"
    )
}

fn oldest_progress_index(log: &VecDeque<RecordPayload>) -> Option<usize> {
    log.iter().position(is_retained_progress)
}

fn oldest_lifecycle_index(log: &VecDeque<RecordPayload>) -> Option<usize> {
    log.iter().position(is_retained_lifecycle)
}

/// Drop the oldest retained transfer progress snapshots until the per-workspace
/// quota `limit` is met again. Upload and download progress snapshots share the
/// same quota.
fn trim_progress_log(log: &mut VecDeque<RecordPayload>, limit: usize) {
    trim_transfer_log(log, limit, is_retained_progress);
}

/// Drop the oldest retained transfer lifecycle events until the per-workspace
/// quota `limit` is met again. Upload and download lifecycle events share the
/// same quota, independent from progress snapshots and non-transfer events.
fn trim_lifecycle_log(log: &mut VecDeque<RecordPayload>, limit: usize) {
    trim_transfer_log(log, limit, is_retained_lifecycle);
}

fn trim_transfer_log(
    log: &mut VecDeque<RecordPayload>,
    limit: usize,
    is_retained: fn(&RecordPayload) -> bool,
) {
    let mut count = log.iter().filter(|record| is_retained(record)).count();
    let mut index = 0;
    while index < log.len() && count > limit {
        if is_retained(&log[index]) {
            log.remove(index);
            count -= 1;
        } else {
            index += 1;
        }
    }
}

struct LaggedState {
    dropped: u64,
    seq: u64,
}

impl EventStream {
    /// Remove and return queued events plus the accumulated lag notices.
    pub fn drain(&self) -> EventDrain {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let events = state.queue.drain(..).collect();
        let lagged = std::mem::take(&mut state.lagged)
            .into_iter()
            .map(|(workspace_id, lag)| LaggedEvents {
                workspace_id,
                dropped: lag.dropped,
                seq: lag.seq,
            })
            .collect();
        EventDrain { events, lagged }
    }
}

struct Subscriber {
    state: std::sync::Weak<Mutex<StreamState>>,
    wake: Option<WakeCallback>,
}

struct Broadcast {
    subscribers: Mutex<Vec<Subscriber>>,
}

impl Broadcast {
    fn new() -> Self {
        Self {
            subscribers: Mutex::new(Vec::new()),
        }
    }

    fn subscribe(&self, wake: Option<WakeCallback>) -> EventStream {
        let state = Arc::new(Mutex::new(StreamState::default()));
        let mut subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subscribers.retain(|subscriber| subscriber.state.strong_count() > 0);
        subscribers.push(Subscriber {
            state: Arc::downgrade(&state),
            wake,
        });
        EventStream { state }
    }

    fn publish(&self, events: Vec<CoreEvent>) {
        if events.is_empty() {
            return;
        }
        let mut subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subscribers.retain(|subscriber| {
            let Some(state) = subscriber.state.upgrade() else {
                return false;
            };
            {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                for event in &events {
                    state.push(event.clone());
                }
            }
            if let Some(wake) = &subscriber.wake {
                wake();
            }
            true
        });
    }
}

struct Workspace {
    chats: Arc<Mutex<crate::chat::Chats>>,
    id: String,
    root: PathBuf,
    name: String,
    fs: NativeWorkspace,
    state: Arc<WorkspaceState>,
    _watcher: Option<WorkspaceWatcher>,
}

const GIT_QUEUE_LIMIT: usize = 32;

#[derive(Default)]
struct GitQueue {
    running: bool,
    waiting: VecDeque<GitWrite>,
}

struct GitWrite {
    method: String,
    params: Value,
    signal: Arc<CancelSignal>,
    complete: Box<dyn FnOnce(Result<Value, ProtocolError>) + Send>,
}

fn cancelled_write() -> ProtocolError {
    ProtocolError::new(ErrorCode::Cancelled, "Git write cancelled before execution")
}

impl Core {
    pub fn is_git_write(method: &str) -> bool {
        GIT_WRITES.contains(&method)
    }

    /// Remote writes share one FIFO across connections. Repository discovery,
    /// locking, cache lookup and mutation all happen off the transport thread.
    pub fn enqueue_git_write(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
        signal: Arc<CancelSignal>,
        complete: impl FnOnce(Result<Value, ProtocolError>) + Send + 'static,
    ) -> Result<(), ProtocolError> {
        if !Self::is_git_write(method) {
            return Err(ProtocolError::new(
                ErrorCode::InvalidParams,
                "expected Git write",
            ));
        }
        let mut slot = signal.lock().unwrap_or_else(|e| e.into_inner());
        if slot.0 {
            return Err(cancelled_write());
        }
        let mut queue = self.git_queue.lock().unwrap_or_else(|e| e.into_inner());
        if queue.waiting.len() >= GIT_QUEUE_LIMIT {
            return Err(ProtocolError::new(
                ErrorCode::Conflict,
                "Git write queue full",
            ));
        }
        if !queue.running {
            let core = self.clone();
            std::thread::Builder::new()
                .name("git-writes".into())
                .spawn(move || core.drain_git_writes())
                .map_err(|e| ProtocolError::new(ErrorCode::Internal, e.to_string()))?;
            queue.running = true;
        }
        let weak = Arc::downgrade(self);
        let key = Arc::downgrade(&signal);
        slot.1 = Some(Box::new(move || {
            let (Some(core), Some(key)) = (weak.upgrade(), key.upgrade()) else {
                return;
            };
            let removed = {
                let mut queue = core.git_queue.lock().unwrap_or_else(|e| e.into_inner());
                queue
                    .waiting
                    .iter()
                    .position(|job| Arc::ptr_eq(&job.signal, &key))
                    .and_then(|index| queue.waiting.remove(index))
            };
            if let Some(job) = removed {
                (job.complete)(Err(cancelled_write()));
            }
        }));
        queue.waiting.push_back(GitWrite {
            method: method.into(),
            params: params.clone(),
            signal: signal.clone(),
            complete: Box::new(complete),
        });
        Ok(())
    }

    fn drain_git_writes(&self) {
        loop {
            let job = {
                let mut queue = self.git_queue.lock().unwrap_or_else(|e| e.into_inner());
                let Some(job) = queue.waiting.pop_front() else {
                    queue.running = false;
                    return;
                };
                job
            };
            // Claim execution under the same lock as Cancel. Once claimed,
            // always report the actual result, even if the client times out.
            let cancelled = {
                let mut slot = job.signal.lock().unwrap_or_else(|e| e.into_inner());
                slot.1.take();
                slot.0
            };
            let result = if cancelled {
                Err(cancelled_write())
            } else {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.call(&job.method, &job.params)
                }))
                .unwrap_or_else(|_| {
                    Err(ProtocolError::new(
                        ErrorCode::Internal,
                        "Git write panicked",
                    ))
                })
            };
            (job.complete)(result);
        }
    }

    fn manager(&self) -> std::sync::MutexGuard<'_, SessionState> {
        self.manager
            .default
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn with_role(mut self, role: cob_server_protocol::RuntimeRole) -> Self {
        self.role = role;
        self
    }

    pub fn role(&self) -> cob_server_protocol::RuntimeRole {
        self.role
    }

    pub fn with_session_store(self, dir: PathBuf) -> std::io::Result<Self> {
        let manager = SessionState::load(dir.join("default.json"))?;
        self.lock_inner().next_id = manager
            .session
            .workspaces
            .iter()
            .filter_map(|ws| ws.id.strip_prefix("ws-")?.parse().ok())
            .max()
            .unwrap_or(0);
        let roots: Vec<_> = manager
            .session
            .workspaces
            .iter()
            .filter(|ws| ws.attached)
            .map(|ws| ws.root.clone())
            .collect();
        *self.manager() = manager;
        for root in roots {
            if let Err(e) = self.open_workspace(&root) {
                log::warn!("restore workspace {root}: {e}");
            }
        }
        let roots = self
            .lock_inner()
            .workspaces
            .iter()
            .map(|w| (w.id.clone(), w.fs.local.clone()))
            .collect();
        self.lock_transfers()
            .restore(dir.join("transfers"), self.transfer_idle_timeout, &roots)?;
        Ok(self)
    }

    /// Only the requesting client may be connected. Detached PTYs and chats
    /// still belong to the user, even when there are no attached workspaces.
    pub fn request_idle_upgrade(&self) -> bool {
        let mut manager = self.manager();
        manager.upgrade_pending = true;
        manager.clients == 1 && self.upgrade_safe()
    }

    /// Serialize the final check and daemon exit with client admission.
    pub fn retire_if_idle(&self, retire: impl FnOnce()) {
        let manager = self.manager();
        if manager.clients == 0 && (manager.stopping || (manager.upgrade_pending && self.upgrade_safe())) {
            retire();
        }
    }

    fn upgrade_safe(&self) -> bool {
        if !self.sessions().list().is_empty() || !self.lock_transfers().is_empty() {
            return false;
        }
        if self
            .git_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running
        {
            return false;
        }
        self.lock_inner().workspaces.iter().all(|workspace| {
            !workspace
                .chats
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .has_live_sessions()
        })
    }

    pub fn client_connected(&self) {
        self.manager().clients += 1;
    }
    pub fn client_disconnected(&self) {
        let mut manager = self.manager();
        manager.clients -= 1;
        if manager.clients == 0 {
            manager.idle_since = now();
        }
    }

    pub fn tree_since(&self, revision: u64) -> Option<SessionSnapshot> {
        let manager = self.manager();
        (manager.session.revision != revision).then(|| manager.snapshot())
    }

    /// Returns true once the last user session has expired.
    pub fn reap_sessions(&self, time: u64, default_secs: u64) -> bool {
        let mut manager = self.manager();
        let ttl = if default_secs == 604800 {
            u64::from(manager.session.idle_days) * 86400
        } else {
            default_secs
        };
        if ttl == 0 {
            return false;
        }
        let expired = manager.clients == 0 && time.saturating_sub(manager.idle_since) >= ttl;
        if expired {
            self.cleanup_expired_transfers();
        }
        let mut changed = false;
        for ws in &mut manager.session.workspaces {
            if expired || (!ws.attached && time.saturating_sub(ws.last_active_at) >= ttl) {
                if self.release_workspace(&ws.id, expired && ws.attached) {
                    for id in terminal_ids(ws) {
                        let _ = self.manager.default.terminals.close(id);
                    }
                    crate::manager::clear_terminals(ws);
                    changed = true;
                }
            }
        }
        if changed {
            manager.session.revision += 1;
        }
        if expired {
            for handle in self.manager.default.terminals.list() {
                let _ = self.manager.default.terminals.close(handle.id());
            }
        }
        expired
    }

    pub fn new() -> Self {
        Self {
            role: cob_server_protocol::RuntimeRole::Combined,
            pushes: Default::default(),
            git_queue: Mutex::default(),
            keyed_git: Mutex::default(),
            keyed_files: Mutex::default(),
            manager: SessionManager {
                default: Session {
                    state: Mutex::default(),
                    inner: Mutex::new(Inner {
                        workspaces: Vec::new(),
                        next_id: 0,
                        git_locks: HashMap::new(),
                    }),
                    terminals: SessionHost::new(),
                },
            },
            broadcast: Arc::new(Broadcast::new()),
            transfers: Mutex::new(transfer::Transfers::new()),
            idempotency: Mutex::new(IdempotencyCache::default()),
            upload_progress_interval: UPLOAD_PROGRESS_EVENT_INTERVAL,
            download_progress_interval: DOWNLOAD_PROGRESS_EVENT_INTERVAL,
            transfer_progress_log_limit: TRANSFER_PROGRESS_LOG_LIMIT,
            transfer_lifecycle_log_limit: TRANSFER_LIFECYCLE_LOG_LIMIT,
            transfer_idle_timeout: transfer::TRANSFER_IDLE_TIMEOUT,
            host_home: None,
        }
    }

    /// Override the minimum interval between upload `progress` events.
    pub fn with_upload_progress_interval(mut self, interval: Duration) -> Self {
        self.upload_progress_interval = interval;
        self
    }

    /// Override the minimum interval between download `progress` events.
    pub fn with_download_progress_interval(mut self, interval: Duration) -> Self {
        self.download_progress_interval = interval;
        self
    }

    /// Override the maximum number of transfer `progress` snapshots retained
    /// per workspace event log. Upload and download progress share the quota.
    ///
    /// A limit of `0` is treated as omitted and keeps
    /// [`TRANSFER_PROGRESS_LOG_LIMIT`]. Values larger than [`EVENT_LOG_LIMIT`]
    /// are accepted but cannot retain more than the bounded event log holds.
    pub fn with_transfer_progress_log_limit(mut self, limit: usize) -> Self {
        self.transfer_progress_log_limit = if limit == 0 {
            TRANSFER_PROGRESS_LOG_LIMIT
        } else {
            limit
        };
        self
    }

    /// Override the maximum number of transfer lifecycle events (`started`,
    /// `completed`, `cancelled`) retained per workspace event log. Upload and
    /// download lifecycle events share this quota independently from the
    /// progress snapshot quota and non-transfer events.
    ///
    /// A limit of `0` is treated as omitted and keeps
    /// [`TRANSFER_LIFECYCLE_LOG_LIMIT`]. Values larger than [`EVENT_LOG_LIMIT`]
    /// are accepted but cannot retain more than the bounded event log holds.
    pub fn with_transfer_lifecycle_log_limit(mut self, limit: usize) -> Self {
        self.transfer_lifecycle_log_limit = if limit == 0 {
            TRANSFER_LIFECYCLE_LOG_LIMIT
        } else {
            limit
        };
        self
    }

    /// Override the idle time after which an unused upload or download session
    /// is discarded and its `cancelled` event is published.
    pub fn with_transfer_idle_timeout(mut self, timeout: Duration) -> Self {
        self.transfer_idle_timeout = timeout;
        self
    }

    /// The server-wide local session registry. Sessions are independent of
    /// opened workspaces and client connections.
    pub fn sessions(&self) -> &SessionHost {
        &self.manager.default.terminals
    }

    /// The authoritative per-session agent-state host attached to
    /// [`Self::sessions`].
    pub fn agents(&self) -> &AgentHost {
        self.manager.default.terminals.agents()
    }

    /// Configure the directory used to persist per-session agent snapshots.
    /// [`Core::new`] keeps agent state in memory with no disk dependency.
    pub fn with_agents_dir(mut self, dir: PathBuf) -> Self {
        let sessions = std::mem::take(&mut self.manager.default.terminals);
        self.manager.default.terminals = sessions.with_agents_dir(dir);
        self
    }

    /// Override the server login directory reported by `host.info`. When
    /// unset, the home directory is resolved from `HOME`, then the current
    /// working directory; the server resolves the platform home directory and
    /// passes it here.
    pub fn with_home_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.host_home = Some(dir.into());
        self
    }

    /// Create an independent event stream for one connection. Events are
    /// fanned out to every live stream; the caller filters by workspace and
    /// topic. Dropping the returned stream removes it from the broadcast.
    pub fn event_stream(&self) -> EventStream {
        self.broadcast.subscribe(None)
    }

    /// Like [`Self::event_stream`], and also invokes `wake` after events are
    /// queued so a transport loop blocked on input can poll promptly.
    pub fn event_stream_with_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) -> EventStream {
        self.broadcast.subscribe(Some(wake))
    }

    /// Open a workspace root, or return the existing workspace for the same
    /// canonical directory.
    pub fn open_workspace(&self, root: &str) -> Result<WorkspaceInfo, CoreError> {
        self.open_bound_workspace(root, None)
    }

    // Session Host assigns the durable id. Never let a service restart or
    // reverse open order bind an existing id to a different filesystem root.
    fn open_bound_workspace(
        &self,
        root: &str,
        binding: Option<&str>,
    ) -> Result<WorkspaceInfo, CoreError> {
        if root.trim().is_empty() {
            return Err(CoreError::invalid_params("workspace root is empty"));
        }
        let fs = NativeWorkspace::new(root).map_err(CoreError::from_fs)?;
        let canonical = fs.root().to_path_buf();
        let mut manager = self.manager();
        let mut inner = self.lock_inner();
        if let Some(id) = binding {
            let number = id
                .strip_prefix("ws-")
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&n| n > 0 && n < u64::MAX && id == format!("ws-{n}"))
                .ok_or_else(|| CoreError::invalid_params("invalid workspace binding"))?;
            if manager
                .session
                .workspaces
                .iter()
                .any(|ws| (ws.id == id) != (Path::new(&ws.root) == canonical))
            {
                return Err(CoreError::new(
                    ErrorCode::Conflict,
                    "workspace binding changed",
                ));
            }
            inner.next_id = inner.next_id.max(number);
        }
        if let Some(existing) = inner
            .workspaces
            .iter()
            .find(|workspace| !workspace.id.starts_with("parent-") && workspace.root == canonical)
        {
            let info = existing.info();
            manager.open(&info)?;
            return Ok(info);
        }
        let saved = manager
            .session
            .workspaces
            .iter()
            .find(|ws| Path::new(&ws.root) == canonical);
        let id = saved
            .map(|ws| ws.id.clone())
            .or_else(|| binding.map(String::from))
            .unwrap_or_else(|| {
                inner.next_id += 1;
                format!("ws-{}", inner.next_id)
            });
        let name = saved.map(|ws| ws.name.clone()).unwrap_or_else(|| {
            canonical
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| canonical.display().to_string())
        });
        let state = Arc::new(WorkspaceState::with_transfer_log_limits(
            id.clone(),
            self.transfer_progress_log_limit,
            self.transfer_lifecycle_log_limit,
        ));
        let watcher = if self.role == cob_server_protocol::RuntimeRole::SessionHost {
            None
        } else {
            let state = state.clone();
            let broadcast = self.broadcast.clone();
            fs.watch(move |batch| broadcast.publish(state.publish_batch(&batch)))
        };
        let workspace = Workspace {
            chats: Default::default(),
            id,
            root: canonical,
            name,
            fs,
            state,
            _watcher: watcher,
        };
        let info = workspace.info();
        manager.open(&info)?;
        inner.workspaces.push(workspace);
        Ok(info)
    }

    /// Give an external editor a contained file handle without attaching
    /// its parent to the user's session or watching an entire drive.
    pub fn open_file_parent(&self, root: &str) -> Result<WorkspaceInfo, CoreError> {
        let fs = NativeWorkspace::new(root).map_err(CoreError::from_fs)?;
        let mut inner = self.lock_inner();
        inner.next_id += 1;
        let id = format!("parent-{}", inner.next_id);
        let workspace = Workspace {
            chats: Default::default(),
            root: fs.root().to_owned(),
            name: String::new(),
            state: Arc::new(WorkspaceState::with_transfer_log_limits(
                id.clone(),
                self.transfer_progress_log_limit,
                self.transfer_lifecycle_log_limit,
            )),
            id,
            fs,
            _watcher: None,
        };
        let info = workspace.info();
        inner.workspaces.push(workspace);
        Ok(info)
    }

    pub fn release_file_parent(&self, id: &str) {
        if id.starts_with("parent-") {
            self.release_workspace(id, false);
        }
    }

    pub fn list_workspaces(&self) -> Vec<WorkspaceInfo> {
        let inner = self.lock_inner();
        inner
            .workspaces
            .iter()
            .filter(|w| !w.id.starts_with("parent-"))
            .map(Workspace::info)
            .collect()
    }

    /// Close one workspace. Returns `false` when the id is not open.
    pub fn close_workspace(&self, workspace_id: &str) -> bool {
        let mut manager = self.manager();
        if manager.detach(workspace_id).is_err() {
            return false;
        }
        if manager
            .session
            .workspaces
            .iter()
            .any(|ws| ws.id == workspace_id && ws.layout.is_some())
        {
            return true;
        }
        self.release_workspace(workspace_id, false)
    }

    fn release_workspace(&self, workspace_id: &str, restarting: bool) -> bool {
        let removed = {
            let mut inner = self.lock_inner();
            let Some(index) = inner
                .workspaces
                .iter()
                .position(|workspace| workspace.id == workspace_id)
            else {
                return false;
            };
            inner.workspaces.remove(index)
        };
        // An attached workspace will reopen on the next daemon launch. Its
        // transfer TTL is independent of the daemon's (possibly shorter) TTL.
        // Explicit close and detached workspace expiry still discard uploads.
        drop(removed);
        if !restarting {
            self.lock_transfers().remove_workspace(workspace_id);
        }
        true
    }

    /// Current `(generation, seq)` position of an open workspace.
    pub fn workspace_position(&self, workspace_id: &str) -> Result<(u64, u64), CoreError> {
        let workspace = self.workspace(workspace_id)?;
        Ok((workspace.state.generation(), workspace.state.seq()))
    }

    /// Events after `after_seq`; `reset = true` when the log cannot replay
    /// from that position. `topics` filters retained events; empty means all.
    pub fn events_since(
        &self,
        workspace_id: &str,
        after_seq: u64,
        topics: &[String],
    ) -> Result<EventsSinceResult, CoreError> {
        let workspace = self.workspace(workspace_id)?;
        Ok(workspace.state.events_since(after_seq, topics))
    }

    /// Dispatch one domain RPC by its wire method name. Mutating file RPCs
    /// that carry an `idempotency_key` replay the cached successful result for
    /// a repeated key with identical parameters.
    pub fn call(&self, method: &str, params: &Value) -> Result<Value, ProtocolError> {
        self.call_with_cancel(method, params, None)
    }

    /// File walkers and read-only Git queries install a cancellation callback
    /// for the duration of their work. Other methods ignore the signal.
    pub fn call_cancellable(
        &self,
        method: &str,
        params: &Value,
        cancel: Option<&CancelSignal>,
    ) -> Result<Value, ProtocolError> {
        self.call_with_cancel(method, params, cancel)
    }

    fn call_with_cancel(
        &self,
        method: &str,
        params: &Value,
        cancel: Option<&CancelSignal>,
    ) -> Result<Value, ProtocolError> {
        if let Some(key) = idempotency_key(method, params)? {
            return self.call_idempotent(method, params, &key, cancel);
        }
        self.dispatch(method, params, cancel)
    }

    fn call_idempotent(
        &self,
        method: &str,
        params: &Value,
        key: &str,
        cancel: Option<&CancelSignal>,
    ) -> Result<Value, ProtocolError> {
        let fingerprint = request_fingerprint(params);
        // Serialize retries in each domain without blocking keyed file RPCs
        // behind a remote push. Cache entries are scoped by method and key.
        let domain = if Self::is_git_write(method) {
            &self.keyed_git
        } else {
            &self.keyed_files
        };
        let _guard = domain.lock().unwrap_or_else(|e| e.into_inner());
        let cache = self
            .idempotency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = cache
            .entries
            .iter()
            .find(|entry| entry.method == method && entry.key == key)
        {
            if entry.fingerprint != fingerprint {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidParams,
                    format!("idempotency key {key:?} was already used with different parameters"),
                ));
            }
            return Ok(entry.result.clone());
        }
        drop(cache);
        let result = self.dispatch(method, params, cancel)?;
        let mut cache = self.idempotency.lock().unwrap_or_else(|e| e.into_inner());
        cache.entries.push_back(IdempotencyEntry {
            method: method.to_string(),
            key: key.to_string(),
            fingerprint,
            result: result.clone(),
        });
        while cache.entries.len() > IDEMPOTENCY_CACHE_LIMIT {
            cache.entries.pop_front();
        }
        Ok(result)
    }

    fn dispatch(
        &self,
        method: &str,
        params: &Value,
        cancel: Option<&CancelSignal>,
    ) -> Result<Value, ProtocolError> {
        match method {
            METHOD_HOST_INFO => {
                let result = host::host_info(self.host_home.as_deref());
                to_value(&result)
            }
            METHOD_HOST_LIST_DIRS => {
                let params: HostPathParams = parse_params(params)?;
                let result = host::list_dirs(&params.path).map_err(ProtocolError::from)?;
                to_value(&result)
            }
            METHOD_HOST_CANONICAL_DIR => {
                let params: HostPathParams = parse_params(params)?;
                let result = host::canonical_dir(&params.path).map_err(ProtocolError::from)?;
                to_value(&HostDirResult { path: result })
            }
            METHOD_AGENT_DISCOVER => {
                let params: Option<cob_server_protocol::AgentDiscoveryParams> =
                    parse_params(params)?;
                let result = host::discover_agents(params.unwrap_or_default());
                to_value(&result)
            }
            cob_server_protocol::METHOD_CHAT => {
                let request: cob_server_protocol::ChatRequest = parse_params(params)?;
                let reply = self.with_workspace(&request.workspace_id, |workspace| {
                    workspace
                        .chats
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .exchange(&workspace.root, request.handle, request.action)
                })?;
                to_value(&reply)
            }
            METHOD_TREE_ATTACH => {
                let request: TreeAttach = parse_params(params)?;
                let manager = self.manager();
                if request.session_id != manager.session.session_id {
                    return Err(ProtocolError::new(ErrorCode::NotFound, "unknown session"));
                }
                to_value(&manager.snapshot())
            }
            METHOD_TREE_UPDATE => {
                let change: TreeUpdate = parse_params(params)?;
                to_value(
                    &self
                        .manager()
                        .update(change, &self.manager.default.terminals)?,
                )
            }
            cob_server_protocol::METHOD_TREE_RENAME => {
                let change: cob_server_protocol::TreeRename = parse_params(params)?;
                if change.name.trim().is_empty() {
                    return Err(CoreError::invalid_params("empty workspace name").into());
                }
                let mut manager = self.manager();
                let mut next = manager.session.clone();
                let row = next
                    .workspaces
                    .iter_mut()
                    .find(|r| r.id == change.workspace_id)
                    .ok_or_else(|| CoreError::workspace_not_found(&change.workspace_id))?;
                let name = change.name.trim();
                row.name = name.to_owned();
                manager.commit(next)?;
                if let Some(runtime) = self
                    .lock_inner()
                    .workspaces
                    .iter_mut()
                    .find(|w| w.id == change.workspace_id)
                {
                    runtime.name = name.to_owned();
                }
                to_value(&true)
            }
            cob_server_protocol::METHOD_TREE_DELETE => {
                let request: CloseWorkspaceParams = parse_params(params)?;
                let mut manager = self.manager();
                let mut next = manager.session.clone();
                let index = next
                    .workspaces
                    .iter()
                    .position(|ws| ws.id == request.workspace_id)
                    .ok_or_else(|| CoreError::workspace_not_found(&request.workspace_id))?;
                let removed = next.workspaces.remove(index);
                manager.commit(next)?;
                for id in terminal_ids(&removed) {
                    let _ = self.manager.default.terminals.close(id);
                }
                self.release_workspace(&request.workspace_id, false);
                to_value(&true)
            }
            METHOD_TREE_DETACH => {
                let request: CloseWorkspaceParams = parse_params(params)?;
                self.manager().detach(&request.workspace_id)?;
                to_value(&true)
            }
            METHOD_TREE_RETENTION => {
                let request: TreeRetention = parse_params(params)?;
                if request.idle_days == 0 {
                    return Err(CoreError::invalid_params("idle_days must be positive").into());
                }
                let mut manager = self.manager();
                let mut next = manager.session.clone();
                next.idle_days = request.idle_days;
                manager.commit(next)?;
                to_value(&true)
            }
            cob_server_protocol::METHOD_SERVICE_BIND
                if self.role == cob_server_protocol::RuntimeRole::Service =>
            {
                let binding: WorkspaceInfo = parse_params(params)?;
                to_value(&self.open_bound_workspace(&binding.root, Some(&binding.id))?)
            }
            METHOD_WORKSPACE_OPEN => {
                let params: OpenWorkspaceParams = parse_params(params)?;
                let info = self
                    .open_workspace(&params.root)
                    .map_err(ProtocolError::from)?;
                to_value(&info)
            }
            METHOD_WORKSPACE_LIST => {
                let result = ListWorkspacesResult {
                    workspaces: self.list_workspaces(),
                };
                to_value(&result)
            }
            METHOD_WORKSPACE_CLOSE => {
                let params: CloseWorkspaceParams = parse_params(params)?;
                let closed = self.close_workspace(&params.workspace_id);
                to_value(&CloseWorkspaceResult { closed })
            }
            METHOD_FILES_LIST => {
                let params: ListFilesParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    files::list(&workspace.id, &workspace.fs, params)
                })?;
                to_value(&result)
            }
            METHOD_FILES_STAT => {
                let params: FilePathParamsAlias = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    files::stat(&workspace.id, &workspace.fs, &params.path)
                })?;
                to_value(&result)
            }
            METHOD_FILES_READ => {
                let params: FilePathParamsAlias = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    files::read(&workspace.id, &workspace.fs, &params.path)
                })?;
                to_value(&result)
            }
            METHOD_FILES_READ_BYTES => {
                let params: FilePathParamsAlias = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    files::read_bytes(&workspace.id, &workspace.fs, &params.path)
                })?;
                to_value(&result)
            }
            METHOD_FILES_WRITE => {
                let params: WriteFileParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    let changed = [params.path.clone()];
                    let result = files::write(&workspace.id, &workspace.fs, params)?;
                    workspace.fs.invalidate_search(&changed);
                    workspace.state.invalidate_git_status();
                    Ok(result)
                })?;
                to_value(&result)
            }
            METHOD_FILES_CREATE => {
                let params: CreateFileParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    let changed = [params.path.clone()];
                    let result = files::create(&workspace.id, &workspace.fs, params)?;
                    workspace.fs.invalidate_search(&changed);
                    workspace.state.invalidate_git_status();
                    Ok(result)
                })?;
                to_value(&result)
            }
            METHOD_FILES_RENAME => {
                let params: TransferFileParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    let changed = [params.from.clone(), params.to.clone()];
                    let result = files::rename(&workspace.fs, params)?;
                    workspace.fs.invalidate_search(&changed);
                    workspace.state.invalidate_git_status();
                    Ok(result)
                })?;
                to_value(&result)
            }
            METHOD_FILES_COPY => {
                let params: TransferFileParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    let changed = [params.to.clone()];
                    let result = files::copy(&workspace.fs, params)?;
                    workspace.fs.invalidate_search(&changed);
                    workspace.state.invalidate_git_status();
                    Ok(result)
                })?;
                to_value(&result)
            }
            METHOD_FILES_DELETE => {
                let params: DeleteFileParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    let changed = [params.path.clone()];
                    let result = files::delete(&workspace.fs, params)?;
                    workspace.fs.invalidate_search(&changed);
                    workspace.state.invalidate_git_status();
                    Ok(result)
                })?;
                to_value(&result)
            }
            METHOD_FILES_RESTORE_TRASH => {
                let params: RestoreTrashParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    let changed = [params.path.clone()];
                    let result = files::restore_trash(&workspace.fs, params)?;
                    workspace.fs.invalidate_search(&changed);
                    workspace.state.invalidate_git_status();
                    Ok(result)
                })?;
                to_value(&result)
            }
            METHOD_FILES_SEARCH => {
                let params: FilesSearchParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    search::search(&workspace.id, &workspace.fs.search_index(), params, cancel)
                })?;
                to_value(&result)
            }
            METHOD_FILES_FIND => {
                let params: FilesFindParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    search::find(&workspace.id, &workspace.fs.search_index(), params, cancel)
                })?;
                to_value(&result)
            }
            METHOD_FILES_UPLOAD_BEGIN => self.upload_begin(parse_params(params)?),
            METHOD_FILES_UPLOAD_CHUNK => self.upload_chunk(params),
            METHOD_FILES_UPLOAD_STATUS => self.upload_status(params),
            METHOD_FILES_UPLOAD_FINISH => self.upload_finish(params),
            METHOD_FILES_UPLOAD_CANCEL => self.upload_cancel(params),
            METHOD_FILES_DOWNLOAD_BEGIN => self.download_begin(parse_params(params)?),
            METHOD_FILES_DOWNLOAD_CHUNK => self.download_chunk(params),
            METHOD_FILES_DOWNLOAD_STATUS => self.download_status(params),
            METHOD_FILES_DOWNLOAD_FINISH => self.download_finish(params),
            METHOD_FILES_DOWNLOAD_CANCEL => self.download_cancel(params),
            METHOD_GIT_STATUS => {
                let query = git::Query::new(cancel)?;
                let params: GitStatusParams = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    workspace.cached_git_status(&query)
                })?;
                query.check()?;
                to_value(&result)
            }
            METHOD_GIT_DIFF => {
                let query = git::Query::new(cancel)?;
                let params: GitDiffParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    query.diff(
                        &workspace.id,
                        &workspace.root,
                        workspace.state.generation(),
                        params,
                    )
                })?;
                query.check()?;
                to_value(&result)
            }
            METHOD_GIT_LOG => {
                let query = git::Query::new(cancel)?;
                let params: GitLogParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    query.log(
                        &workspace.id,
                        &workspace.root,
                        workspace.state.generation(),
                        params,
                    )
                })?;
                query.check()?;
                to_value(&result)
            }
            METHOD_GIT_SHOW => {
                let query = git::Query::new(cancel)?;
                let params: GitShowParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_workspace(&workspace_id, |workspace| {
                    query.show(
                        &workspace.id,
                        &workspace.root,
                        workspace.state.generation(),
                        params,
                    )
                })?;
                query.check()?;
                to_value(&result)
            }
            METHOD_GIT_BRANCHES => {
                let query = git::Query::new(cancel)?;
                let params: GitBranchesParams = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    query.branches(&workspace.id, &workspace.root, workspace.state.generation())
                })?;
                query.check()?;
                to_value(&result)
            }
            cob_server_protocol::METHOD_GIT_REPOSITORY => {
                let params: GitBranchesParams = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    git::repository(&workspace.root)
                })?;
                to_value(&result)
            }
            cob_server_protocol::METHOD_GIT_STASH_SHOW => {
                let params: GitShowParams = parse_params(params)?;
                let result = self.with_workspace(&params.workspace_id, |workspace| {
                    git::stash_show(
                        &workspace.id,
                        &workspace.root,
                        workspace.state.generation(),
                        &params.revision,
                    )
                })?;
                to_value(&result)
            }
            cob_server_protocol::METHOD_GIT_ACTION => {
                let params: cob_server_protocol::GitActionParams = parse_params(params)?;
                let result = self.with_git_write(&params.workspace_id, |workspace| {
                    let result = git::action(&workspace.root, params.action);
                    if result.is_err() {
                        // Stash application and pull can leave a changed working tree.
                        self.broadcast.publish(workspace.state.publish_git_change());
                    }
                    result
                })?;
                to_value(&result)
            }
            METHOD_GIT_STAGE => {
                let params: GitPathsParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::stage(&workspace.root, params)
                })?;
                to_value(&result)
            }
            METHOD_GIT_UNSTAGE => {
                let params: GitPathsParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::unstage(&workspace.root, params)
                })?;
                to_value(&result)
            }
            METHOD_GIT_DISCARD => {
                let params: GitDiscardParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::discard(&workspace.root, params)
                })?;
                to_value(&result)
            }
            METHOD_GIT_MERGE
            | METHOD_GIT_REBASE
            | METHOD_GIT_CHERRY_PICK
            | cob_server_protocol::METHOD_GIT_REVERT => {
                let params: cob_server_protocol::GitIntegrationParams = parse_params(params)?;
                let operation = match method {
                    METHOD_GIT_MERGE => "merge",
                    METHOD_GIT_REBASE => "rebase",
                    cob_server_protocol::METHOD_GIT_REVERT => "revert",
                    _ => "cherry-pick",
                };
                let result = self.with_git_write(&params.workspace_id, |workspace| {
                    let result = git::integrate(&workspace.root, operation, &params);
                    // A failed command can leave a changed index and a paused operation.
                    if matches!(&result, Err(error) if error.code == ErrorCode::Conflict) {
                        self.broadcast.publish(workspace.state.publish_git_change());
                    }
                    result
                })?;
                to_value(&result)
            }
            METHOD_GIT_COMMIT => {
                let params: GitCommitParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::commit(&workspace.id, &workspace.root, params)
                })?;
                to_value(&result)
            }
            cob_server_protocol::METHOD_GIT_PUSH_STATUS => {
                let request: GitPushParams = parse_params(params)?;
                let key = idempotency_key(METHOD_GIT_PUSH, params)?.ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::InvalidParams,
                        "push status requires idempotency_key",
                    )
                })?;
                to_value(&self.pushes.status(&request.workspace_id, &key)?)
            }
            METHOD_GIT_PUSH => {
                let params: GitPushParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    self.pushes.run(&workspace.root, params)
                })?;
                to_value(&result)
            }
            cob_server_protocol::METHOD_GIT_WORKTREE_CREATE => {
                let params: GitBranchParams = parse_params(params)?;
                let result = self.with_git_write(&params.workspace_id, |workspace| {
                    cob_git::GitRepo::new(&workspace.root)
                        .and_then(|repo| repo.create_worktree(&params.name))
                        .map_err(CoreError::from_git)?;
                    Ok(cob_server_protocol::OperationResult::ok())
                })?;
                to_value(&result)
            }
            METHOD_GIT_BRANCH_CREATE => {
                let params: GitBranchParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::branch_create(&workspace.root, params)
                })?;
                to_value(&result)
            }
            METHOD_GIT_BRANCH_SWITCH => {
                let params: GitBranchParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::branch_switch(&workspace.root, params)
                })?;
                to_value(&result)
            }
            METHOD_GIT_BRANCH_DELETE => {
                let params: GitBranchDeleteParams = parse_params(params)?;
                let workspace_id = params.workspace_id.clone();
                let result = self.with_git_write(&workspace_id, |workspace| {
                    git::branch_delete(&workspace.root, params)
                })?;
                to_value(&result)
            }
            METHOD_EVENTS_SINCE => {
                let params: EventsSinceParams = parse_params(params)?;
                let result =
                    self.events_since(&params.workspace_id, params.after_seq, &params.topics)?;
                to_value(&result)
            }
            other => Err(ProtocolError::new(
                ErrorCode::UnknownMethod,
                format!("unknown method: {other}"),
            )),
        }
    }

    fn upload_begin(&self, params: UploadBeginParams) -> Result<Value, ProtocolError> {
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

    fn upload_chunk(&self, params: &Value) -> Result<Value, ProtocolError> {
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

    fn upload_status(&self, params: &Value) -> Result<Value, ProtocolError> {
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

    fn upload_finish(&self, params: &Value) -> Result<Value, ProtocolError> {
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

    fn upload_cancel(&self, params: &Value) -> Result<Value, ProtocolError> {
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

    fn download_begin(&self, params: DownloadBeginParams) -> Result<Value, ProtocolError> {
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

    fn download_chunk(&self, params: &Value) -> Result<Value, ProtocolError> {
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

    fn download_status(&self, params: &Value) -> Result<Value, ProtocolError> {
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

    fn download_finish(&self, params: &Value) -> Result<Value, ProtocolError> {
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

    fn download_cancel(&self, params: &Value) -> Result<Value, ProtocolError> {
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
    fn cleanup_expired_transfers(&self) {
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

    fn lock_transfers(&self) -> std::sync::MutexGuard<'_, transfer::Transfers> {
        self.transfers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn workspace(&self, workspace_id: &str) -> Result<WorkspaceHandle, CoreError> {
        let inner = self.lock_inner();
        let workspace = inner
            .workspaces
            .iter()
            .find(|workspace| workspace.id == workspace_id)
            .ok_or_else(|| CoreError::workspace_not_found(workspace_id))?;
        Ok(workspace.handle())
    }

    fn with_workspace<T>(
        &self,
        workspace_id: &str,
        run: impl FnOnce(&WorkspaceHandle) -> Result<T, CoreError>,
    ) -> Result<T, ProtocolError> {
        let workspace = self.workspace(workspace_id).map_err(ProtocolError::from)?;
        run(&workspace).map_err(ProtocolError::from)
    }

    /// Run one Git mutation while holding the per-repository write lock. The
    /// lock is keyed by the repository's git directory so two workspace roots
    /// inside the same repository serialize their index writes.
    fn with_git_write<T>(
        &self,
        workspace_id: &str,
        run: impl FnOnce(&WorkspaceHandle) -> Result<T, CoreError>,
    ) -> Result<T, ProtocolError> {
        let workspace = self.workspace(workspace_id).map_err(ProtocolError::from)?;
        let lock = {
            let key = git_repository_key(&workspace.root);
            let mut inner = self.lock_inner();
            inner
                .git_locks
                .entry(key)
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let outcome = run(&workspace);
        if outcome.is_ok() {
            workspace.fs.invalidate_search(&[]);
            // A successful mutation changes repository state immediately;
            // publish the event instead of waiting for the file watcher.
            let events = workspace.state.publish_git_change();
            self.broadcast.publish(events);
        }
        outcome.map_err(ProtocolError::from)
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.manager
            .default
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Default for Core {
    fn default() -> Self {
        Self::new()
    }
}

/// A cheap snapshot of one workspace that runs filesystem or Git work without
/// holding the registry lock.
struct WorkspaceHandle {
    chats: Arc<Mutex<crate::chat::Chats>>,
    id: String,
    root: PathBuf,
    fs: NativeWorkspace,
    state: Arc<WorkspaceState>,
}

impl Workspace {
    fn info(&self) -> WorkspaceInfo {
        WorkspaceInfo {
            id: self.id.clone(),
            root: self.root.to_string_lossy().into_owned(),
            name: self.name.clone(),
            generation: self.state.generation(),
        }
    }

    fn handle(&self) -> WorkspaceHandle {
        WorkspaceHandle {
            chats: self.chats.clone(),
            id: self.id.clone(),
            root: self.root.clone(),
            fs: self.fs.clone(),
            state: self.state.clone(),
        }
    }
}

impl WorkspaceHandle {
    /// Return `git status` for the current workspace generation, reusing the
    /// cached result until a watcher batch or mutation invalidates it.
    fn cached_git_status(&self, query: &git::Query<'_>) -> Result<GitStatusResult, CoreError> {
        let generation = self.state.generation();
        self.state.cached_git_status(generation, || {
            let result = query.status(&self.id, &self.root, generation)?;
            query.check()?;
            Ok(result)
        })
    }
}

struct WorkspaceState {
    id: String,
    generation: AtomicU64,
    seq: AtomicU64,
    log: Mutex<VecDeque<RecordPayload>>,
    // Updated and read under the log lock, including for interior evictions.
    last_evicted_file_seq: AtomicU64,
    /// Shared upload/download progress snapshot quota for this workspace.
    transfer_progress_log_limit: usize,
    /// Shared upload/download lifecycle event quota for this workspace.
    transfer_lifecycle_log_limit: usize,
    /// Cached `git status` keyed by workspace generation. Watcher batches
    /// advance the generation; direct file mutations clear the entry.
    git_status: Mutex<Option<(u64, GitStatusResult)>>,
    /// Time of the latest immediate `git.changed` event. The next watcher
    /// batch of `.git/` metadata only suppresses its duplicate `git.changed`.
    pending_git_notice: Mutex<Option<Instant>>,
}

impl WorkspaceState {
    #[cfg(test)]
    fn new(id: String) -> Self {
        Self::with_transfer_log_limits(
            id,
            TRANSFER_PROGRESS_LOG_LIMIT,
            TRANSFER_LIFECYCLE_LOG_LIMIT,
        )
    }

    #[cfg(test)]
    fn with_transfer_progress_log_limit(id: String, limit: usize) -> Self {
        Self::with_transfer_log_limits(id, limit, TRANSFER_LIFECYCLE_LOG_LIMIT)
    }

    #[cfg(test)]
    fn with_transfer_lifecycle_log_limit(id: String, limit: usize) -> Self {
        Self::with_transfer_log_limits(id, TRANSFER_PROGRESS_LOG_LIMIT, limit)
    }

    fn with_transfer_log_limits(id: String, progress_limit: usize, lifecycle_limit: usize) -> Self {
        Self {
            id,
            generation: AtomicU64::new(0),
            seq: AtomicU64::new(0),
            log: Mutex::new(VecDeque::new()),
            last_evicted_file_seq: AtomicU64::new(0),
            transfer_progress_log_limit: if progress_limit == 0 {
                TRANSFER_PROGRESS_LOG_LIMIT
            } else {
                progress_limit
            },
            transfer_lifecycle_log_limit: if lifecycle_limit == 0 {
                TRANSFER_LIFECYCLE_LOG_LIMIT
            } else {
                lifecycle_limit
            },
            git_status: Mutex::new(None),
            pending_git_notice: Mutex::new(None),
        }
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    fn cached_git_status(
        &self,
        generation: u64,
        compute: impl FnOnce() -> Result<GitStatusResult, CoreError>,
    ) -> Result<GitStatusResult, CoreError> {
        {
            let cache = self
                .git_status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((cached_generation, result)) = cache.as_ref()
                && *cached_generation == generation
            {
                return Ok(result.clone());
            }
        }
        let result = compute()?;
        let mut cache = self
            .git_status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cache = Some((generation, result.clone()));
        Ok(result)
    }

    fn invalidate_git_status(&self) {
        let mut cache = self
            .git_status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cache = None;
    }

    fn append_events(&self, pending: Vec<(String, Value)>) -> Vec<CoreEvent> {
        let mut log = self
            .log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut events = Vec::with_capacity(pending.len());
        for (topic, payload) in pending {
            let transfer_meta = transfer_event_identity(&topic, &payload).map(|(kind, id)| {
                (
                    kind == "progress",
                    kind == "completed" || kind == "cancelled",
                    id.to_string(),
                )
            });
            let is_progress = transfer_meta.as_ref().is_some_and(|meta| meta.0);
            let is_terminal = transfer_meta.as_ref().is_some_and(|meta| meta.1);
            let is_lifecycle = transfer_meta.is_some() && !is_progress;
            if is_progress || is_terminal {
                let transfer_id = &transfer_meta.as_ref().expect("transfer event").2;
                // Keep at most one retained progress snapshot per transfer; a
                // terminal event supersedes it.
                log.retain(|record| !is_retained_progress_for(record, &topic, transfer_id));
            }
            let mut retain_in_log = true;
            if is_progress && log.len() >= EVENT_LOG_LIMIT {
                if let Some(index) = oldest_progress_index(&log) {
                    log.remove(index);
                } else {
                    // Keep the log full of non-progress events instead of
                    // evicting them for a best-effort progress snapshot.
                    retain_in_log = false;
                }
            } else if is_lifecycle && log.len() >= EVENT_LOG_LIMIT {
                if let Some(index) = oldest_lifecycle_index(&log) {
                    log.remove(index);
                } else {
                    // A full log of ordinary or progress events is never
                    // evicted for a transfer lifecycle event.
                    retain_in_log = false;
                }
            }
            let seq = self.seq.fetch_add(1, Ordering::AcqRel) + 1;
            let record = RecordPayload {
                topic,
                seq,
                payload,
            };
            if retain_in_log {
                log.push_back(record.clone());
                if is_progress {
                    trim_progress_log(&mut log, self.transfer_progress_log_limit);
                } else if is_lifecycle {
                    trim_lifecycle_log(&mut log, self.transfer_lifecycle_log_limit);
                }
                if log.len() > EVENT_LOG_LIMIT {
                    let is_file = |r: &RecordPayload| r.topic == TOPIC_FILES_CHANGED;
                    let index = if is_file(&record)
                        && !is_file(&log[0])
                        && log.iter().filter(|r| is_file(r)).count() > FILE_CHANGE_SOFT_LIMIT
                    {
                        log.iter()
                            .position(is_file)
                            .expect("just appended file event")
                    } else {
                        0
                    };
                    let removed = log.remove(index).expect("overflowing log");
                    if is_file(&removed) {
                        self.last_evicted_file_seq
                            .store(removed.seq, Ordering::Relaxed);
                    }
                }
            }
            events.push(CoreEvent {
                workspace_id: self.id.clone(),
                record,
            });
        }
        events
    }

    fn publish_batch(&self, batch: &WatchBatch) -> Vec<CoreEvent> {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let suppress_git_event = batch.git_changed && self.consume_git_notice(batch);
        let git_changed = batch.git_changed && !suppress_git_event;
        let files_payload = FilesChangedPayload {
            workspace_id: self.id.clone(),
            generation,
            paths: batch.paths.clone(),
            tree_paths: batch.tree_paths.clone(),
            overflow: batch.overflow,
            git_changed,
        };
        let mut pending = vec![(
            TOPIC_FILES_CHANGED.to_string(),
            serde_json::to_value(files_payload).unwrap_or(Value::Null),
        )];
        if git_changed {
            let git_payload = GitChangedPayload {
                workspace_id: self.id.clone(),
                generation,
            };
            pending.push((
                TOPIC_GIT_CHANGED.to_string(),
                serde_json::to_value(git_payload).unwrap_or(Value::Null),
            ));
        }
        self.append_events(pending)
    }

    /// Return true when a recent immediate `git.changed` already covers this
    /// batch: every changed path is Git metadata and the notice is still fresh.
    fn consume_git_notice(&self, batch: &WatchBatch) -> bool {
        let notice = self
            .pending_git_notice
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let Some(at) = notice else {
            return false;
        };
        if at.elapsed() > GIT_EVENT_DEDUPE_WINDOW || batch.overflow || batch.paths.is_empty() {
            return false;
        }
        batch
            .paths
            .iter()
            .all(|path| path == ".git" || path.starts_with(".git/"))
    }

    /// Publish a `git.changed` event immediately after a successful Git
    /// mutation, advancing the generation so caches invalidate without waiting
    /// for the debounced file watcher batch.
    fn publish_git_change(&self) -> Vec<CoreEvent> {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        *self
            .pending_git_notice
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
        let payload = GitChangedPayload {
            workspace_id: self.id.clone(),
            generation,
        };
        self.append_events(vec![(
            TOPIC_GIT_CHANGED.to_string(),
            serde_json::to_value(payload).unwrap_or(Value::Null),
        )])
    }

    fn events_since(&self, after_seq: u64, topics: &[String]) -> EventsSinceResult {
        let log = self
            .log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let generation = self.generation();
        let current_seq = self.seq();
        let wants_files = topics.is_empty() || topics.iter().any(|t| t == TOPIC_FILES_CHANGED);
        let mut reset = after_seq > current_seq
            || (wants_files && after_seq < self.last_evicted_file_seq.load(Ordering::Relaxed));
        if !reset
            && after_seq < current_seq
            && let Some(front) = log.front()
        {
            // `after_seq + 1` must still be retained for a gapless replay.
            // Retention is checked against the whole log; a topic filter can
            // still reset conservatively when other topics overflowed.
            if after_seq.checked_add(1).is_none_or(|next| front.seq > next) {
                reset = true;
            }
        }
        let wanted: HashSet<&str> = topics.iter().map(String::as_str).collect();
        let events = if reset {
            Vec::new()
        } else {
            log.iter()
                .filter(|record| record.seq > after_seq)
                .filter(|record| wanted.is_empty() || wanted.contains(record.topic.as_str()))
                .map(|record| cob_server_protocol::EventRecord {
                    topic: record.topic.clone(),
                    seq: record.seq,
                    payload: record.payload.clone(),
                })
                .collect()
        };
        EventsSinceResult {
            workspace_id: self.id.clone(),
            generation,
            seq: current_seq,
            events,
            reset,
        }
    }
}

/// Extract a validated idempotency key from mutating file RPC parameters.
fn idempotency_key(method: &str, params: &Value) -> Result<Option<String>, ProtocolError> {
    if !IDEMPOTENT_FILE_METHODS.contains(&method) && !Core::is_git_write(method) {
        return Ok(None);
    }
    let Some(value) = params.get("idempotency_key") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(key) = value.as_str() else {
        return Err(ProtocolError::new(
            ErrorCode::InvalidParams,
            "idempotency_key must be a string",
        ));
    };
    if key.is_empty() || key.len() > 200 || key.chars().any(char::is_control) {
        return Err(ProtocolError::new(
            ErrorCode::InvalidParams,
            "idempotency_key must be 1-200 bytes without control characters",
        ));
    }
    Ok(Some(key.to_string()))
}

fn request_fingerprint(params: &Value) -> String {
    use sha1::{Digest, Sha1};

    let mut value = params.clone();
    if let Some(object) = value.as_object_mut() {
        object.remove("idempotency_key");
    }
    let serialized = serde_json::to_vec(&value).unwrap_or_default();
    let digest = Sha1::digest(&serialized);
    let mut fingerprint = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(fingerprint, "{byte:02x}");
    }
    fingerprint
}

fn not_found_transfer(kind: &str, id: &str) -> CoreError {
    CoreError::new(
        ErrorCode::NotFound,
        format!("{kind} session not found: {id}"),
    )
}

fn git_repository_key(root: &Path) -> PathBuf {
    let key = gix::discover(root)
        .ok()
        .map(|repo| repo.git_dir().to_path_buf())
        .unwrap_or_else(|| root.to_path_buf());
    std::fs::canonicalize(&key).unwrap_or(key)
}

fn parse_params<T: DeserializeOwned>(params: &Value) -> Result<T, ProtocolError> {
    serde_json::from_value(params.clone()).map_err(|error| {
        ProtocolError::new(
            ErrorCode::InvalidParams,
            format!("invalid request parameters: {error}"),
        )
    })
}

fn to_value<T: Serialize>(value: &T) -> Result<Value, ProtocolError> {
    serde_json::to_value(value)
        .map_err(|error| ProtocolError::new(ErrorCode::Internal, error.to_string()))
}

enum WatchMessage {
    Event(notify::Result<notify::Event>),
    Stop,
}

/// Native filesystem root shared by the daemon and in-process desktop.
/// Opening an external file should never start a watcher. Both hosts hold
/// a separate subscription for the desired lifetime.
#[derive(Clone)]
pub struct NativeWorkspace {
    local: LocalFs,
    // The watcher owns the index. An unwatched workspace must not reuse
    // snapshots across searches (e.g. after hiding the local file dock).
    search: Arc<Mutex<std::sync::Weak<SearchIndex>>>,
}

impl std::ops::Deref for NativeWorkspace {
    type Target = LocalFs;
    fn deref(&self) -> &LocalFs {
        &self.local
    }
}

impl NativeWorkspace {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, cob_fs::FsError> {
        Ok(Self {
            local: LocalFs::new(root)?,
            search: Arc::default(),
        })
    }

    pub fn search_index(&self) -> Arc<SearchIndex> {
        self.search
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .upgrade()
            .unwrap_or_else(|| Arc::new(SearchIndex::new(self.root())))
    }

    /// Publish known changes before returning a successful mutation. Empty
    /// paths signal an unbounded change such as switching branches.
    pub fn invalidate_search(&self, paths: &[String]) {
        if let Some(index) = self
            .search
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .upgrade()
        {
            index.invalidate(paths, true, paths.is_empty());
        }
    }

    /// The sink runs on the coalescing worker, outside the notify callback.
    pub fn watch(&self, sink: impl FnMut(WatchBatch) + Send + 'static) -> Option<WorkspaceWatcher> {
        let index = Arc::new(SearchIndex::new(self.root()));
        let watcher = start_watcher(self.root(), index.clone(), sink)?;
        *self.search.lock().unwrap_or_else(|p| p.into_inner()) = Arc::downgrade(&index);
        Some(watcher)
    }
}

/// Drop to stop this subscription, including its debounce worker.
pub struct WorkspaceWatcher {
    stop_tx: Option<mpsc::Sender<WatchMessage>>,
    _watcher: notify::RecommendedWatcher,
}

impl Drop for WorkspaceWatcher {
    fn drop(&mut self) {
        if let Some(stop) = self.stop_tx.take() {
            let _ = stop.send(WatchMessage::Stop);
        }
    }
}

fn start_watcher(
    root: &Path,
    index: Arc<SearchIndex>,
    sink: impl FnMut(WatchBatch) + Send + 'static,
) -> Option<WorkspaceWatcher> {
    let (msg_tx, msg_rx) = mpsc::channel();
    let callback_tx = msg_tx.clone();
    let index_root = root.to_path_buf();
    let mut watcher =
        match notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
            // Invalidate before the 350 ms UI debounce, even during sustained writes.
            match &result {
                Ok(event) if event.need_rescan() => index.invalidate(&[], false, true),
                Ok(event) if !matches!(event.kind, notify::EventKind::Access(_)) => {
                    let structural = !matches!(
                        event.kind,
                        notify::EventKind::Modify(notify::event::ModifyKind::Data(_))
                    );
                    let paths: Vec<_> = event
                        .paths
                        .iter()
                        .filter_map(|path| path.strip_prefix(&index_root).ok())
                        .map(|path| path.to_string_lossy().replace('\\', "/"))
                        .collect();
                    index.invalidate(&paths, structural, paths.is_empty());
                }
                Err(_) => index.invalidate(&[], false, true),
                // Reads must not keep resetting the quiet window for writes.
                _ => return,
            }
            let _ = callback_tx.send(WatchMessage::Event(result));
        }) {
            Ok(watcher) => watcher,
            Err(error) => {
                log::warn!("workspace watcher for {}: {error}", root.display());
                return None;
            }
        };
    if let Err(error) = watcher.watch(root, RecursiveMode::Recursive) {
        log::warn!("workspace watcher {}: {error}", root.display());
        return None;
    }
    let watch_root = root.to_path_buf();
    let spawn = std::thread::Builder::new()
        .name("cobdeck-workspace-watch".to_string())
        .spawn(move || {
            run_watch_loop(msg_rx, watch_root, sink);
        });
    if let Err(error) = spawn {
        log::warn!("workspace watcher thread: {error}");
        return None;
    }
    Some(WorkspaceWatcher {
        stop_tx: Some(msg_tx),
        _watcher: watcher,
    })
}

fn watch_batch_wait(first: Instant, last: Instant, now: Instant) -> Duration {
    let deadline = (first + WATCH_MAX_WAIT).min(last + WATCH_QUIET_DURATION);
    deadline.saturating_duration_since(now)
}

fn run_watch_loop(
    msg_rx: mpsc::Receiver<WatchMessage>,
    watch_root: PathBuf,
    mut sink: impl FnMut(WatchBatch),
) {
    loop {
        let first = match msg_rx.recv() {
            Ok(WatchMessage::Event(event)) => event,
            Ok(WatchMessage::Stop) | Err(_) => return,
        };
        let Some(batch) = collect_watch_batch(
            &watch_root,
            first,
            |wait| msg_rx.recv_timeout(wait),
            Instant::now,
        ) else {
            return;
        };
        if !batch.paths.is_empty() || batch.overflow {
            sink(batch);
        }
    }
}

/// A stop or disconnect abandons the batch when its workspace has gone away.
/// The clock and timed receive can also be driven by a synthetic event stream.
fn collect_watch_batch(
    root: &Path,
    first: notify::Result<notify::Event>,
    mut receive: impl FnMut(Duration) -> Result<WatchMessage, mpsc::RecvTimeoutError>,
    now: impl Fn() -> Instant,
) -> Option<WatchBatch> {
    let started = now();
    let mut last = started;
    let mut paths = HashSet::new();
    let mut tree_paths = HashSet::new();
    let mut overflow = false;
    collect_watch_event(first, &mut paths, &mut tree_paths, &mut overflow);
    loop {
        let wait = watch_batch_wait(started, last, now());
        // A zero timeout can still dequeue a message from a busy channel.
        if wait.is_zero() {
            break;
        }
        match receive(wait) {
            Ok(WatchMessage::Event(event)) => {
                last = now();
                collect_watch_event(event, &mut paths, &mut tree_paths, &mut overflow);
            }
            Ok(WatchMessage::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(mpsc::RecvTimeoutError::Timeout) => break,
        }
    }
    Some(prepare_watch_batch(root, paths, tree_paths, overflow))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchBatch {
    pub paths: Vec<String>,
    pub tree_paths: Vec<String>,
    pub overflow: bool,
    pub git_changed: bool,
}

fn collect_watch_event(
    result: notify::Result<notify::Event>,
    paths: &mut HashSet<PathBuf>,
    tree_paths: &mut HashSet<PathBuf>,
    overflow: &mut bool,
) {
    match result {
        Ok(event) => {
            // Rescan takes precedence over the event kind and can be pathless.
            *overflow |= event.need_rescan();
            if matches!(event.kind, notify::EventKind::Access(_)) {
                return;
            }
            let structural = !matches!(
                event.kind,
                notify::EventKind::Modify(notify::event::ModifyKind::Data(_))
            );
            for path in event.paths {
                if paths.len() >= MAX_WATCH_PATHS && !paths.contains(&path) {
                    *overflow = true;
                    continue;
                }
                if structural {
                    tree_paths.insert(path.clone());
                }
                paths.insert(path);
            }
        }
        Err(error) => {
            *overflow = true;
            log::debug!("workspace watcher event error: {error}");
        }
    }
}

fn prepare_watch_batch(
    root: &Path,
    paths: HashSet<PathBuf>,
    tree_paths: HashSet<PathBuf>,
    overflow: bool,
) -> WatchBatch {
    fn relative_paths(root: &Path, paths: HashSet<PathBuf>) -> Vec<String> {
        let mut relative = Vec::new();
        for path in paths {
            let Ok(stripped) = path.strip_prefix(root) else {
                continue;
            };
            let relative_path = stripped.to_string_lossy().replace('\\', "/");
            if relative_path.is_empty() {
                continue;
            }
            relative.push(relative_path);
        }
        relative.sort_unstable();
        relative.dedup();
        relative
    }
    let paths = relative_paths(root, paths);
    let tree_paths = relative_paths(root, tree_paths);
    let git_changed = !paths.is_empty() || overflow;
    WatchBatch {
        paths,
        tree_paths,
        overflow,
        git_changed,
    }
}

#[cfg(test)]
mod tests;
