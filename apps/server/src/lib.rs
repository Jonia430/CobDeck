//! `cobdeck-server` protocol engine.
//!
//! The binary exposes stdin/stdout (`--stdio`) as one protocol connection.
//! [`Connection`] is transport-agnostic so the same state machine can later
//! back a Unix-socket listener without changing message handling.

mod runtime;
pub mod state;
pub mod transport;

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cob_server_core::{
    AgentStream, Core, EventDrain, EventStream, LaggedEvents, SessionPush, SessionPushKind,
    SessionStream,
};
use cob_server_protocol::{
    AgentChangedEnvelope, AgentRespondParams, AgentRespondResult, AgentSnapshot,
    AgentSnapshotParams, CAPABILITY_AGENT, CAPABILITY_CHAT, CAPABILITY_ECHO, CAPABILITY_EVENTS,
    CAPABILITY_FILES, CAPABILITY_GIT, CAPABILITY_HEALTH, CAPABILITY_HOST, CAPABILITY_SEARCH,
    CAPABILITY_SESSION, CAPABILITY_TERMINAL, CAPABILITY_WORKSPACE, ClientMessage,
    DEFAULT_HEARTBEAT_INTERVAL_MS, ErrorCode, EventsLaggedPayload, HealthResult,
    METHOD_AGENT_DISCOVER, METHOD_AGENT_LIST, METHOD_AGENT_RESPOND, METHOD_AGENT_SEEN,
    METHOD_AGENT_SNAPSHOT, METHOD_EVENTS_SUBSCRIBE, METHOD_EVENTS_UNSUBSCRIBE, METHOD_FILES_FIND,
    METHOD_FILES_SEARCH, METHOD_GIT_BRANCHES, METHOD_GIT_DIFF, METHOD_GIT_LOG, METHOD_GIT_SHOW,
    METHOD_GIT_STATUS, METHOD_SESSION_ACK, METHOD_SESSION_ATTACH, METHOD_SESSION_CLOSE,
    METHOD_SESSION_CREATE, METHOD_SESSION_DETACH, METHOD_SESSION_INPUT, METHOD_SESSION_LIST,
    METHOD_SESSION_RESIZE, METHOD_SESSION_SET_PALETTE, METHOD_TERMINAL_SNAPSHOT, OperationResult,
    PROTOCOL_VERSION, PlatformInfo, ProtocolError, ServerInfo, ServerMessage, SessionAckParams,
    SessionAttachParams, SessionCloseParams, SessionLaunch, SessionDetachParams,
    SessionInputParams, SessionResizeParams, SessionSetPaletteParams, SubscribeEventsParams,
    SubscribeEventsResult, TOPIC_AGENT_CHANGED, TOPIC_EVENTS_LAGGED, TOPIC_TERMINAL_SNAPSHOT,
    TerminalSnapshotEnvelope, TerminalSnapshotParams, UnsubscribeEventsParams,
    UnsubscribeEventsResult, decode, echo_payload, write_message,
};

/// How many heartbeat intervals may pass without a pong before the server
/// treats the peer as gone.
pub const HEARTBEAT_MISS_LIMIT: u32 = 3;

/// Default idle lifetime of a detached session kept by the daemon: seven days.
pub const DEFAULT_SESSION_IDLE_TTL_SECS: u64 = 7 * 24 * 60 * 60;

/// Upper bound on how long a connection waits between drains while at least
/// one background request (search, read-only Git query or agent discovery)
/// runs on a worker thread. Keeping the wait short lets completed responses
/// reach the client promptly without delaying heartbeats.
const PENDING_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Static configuration of one server process.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub server_version: String,
    pub platform: PlatformInfo,
    pub capabilities: Vec<String>,
    pub heartbeat_interval: Duration,
    /// Detached sessions idle for at least this many seconds are reaped by the
    /// daemon. `0` disables reaping.
    pub session_idle_ttl_secs: u64,
}

impl ServerConfig {
    /// Build the default configuration for this build.
    pub fn new() -> Self {
        Self {
            server_version: env!("CARGO_PKG_VERSION").to_string(),
            platform: PlatformInfo::current(),
            capabilities: vec![
                CAPABILITY_HEALTH.to_string(),
                CAPABILITY_ECHO.to_string(),
                CAPABILITY_WORKSPACE.to_string(),
                CAPABILITY_FILES.to_string(),
                cob_server_protocol::METHOD_FILES_OPEN_PARENT.into(),
                CAPABILITY_GIT.to_string(),
                CAPABILITY_EVENTS.to_string(),
                CAPABILITY_SEARCH.to_string(),
                CAPABILITY_SESSION.to_string(),
                CAPABILITY_TERMINAL.to_string(),
                cob_server_protocol::CAPABILITY_TERMINAL_VIEW.into(),
                CAPABILITY_AGENT.to_string(),
                CAPABILITY_CHAT.to_string(),
                cob_server_protocol::CAPABILITY_CHAT_ACCOUNT_USAGE.to_string(),
                CAPABILITY_HOST.to_string(),
                cob_server_protocol::CAPABILITY_TREE.to_string(),
            ],
            heartbeat_interval: Duration::from_millis(DEFAULT_HEARTBEAT_INTERVAL_MS),
            session_idle_ttl_secs: DEFAULT_SESSION_IDLE_TTL_SECS,
        }
    }

    pub fn with_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.heartbeat_interval = interval;
        self
    }

    pub fn with_session_idle_ttl_secs(mut self, ttl_secs: u64) -> Self {
        self.session_idle_ttl_secs = ttl_secs;
        self
    }

    /// One-shot description printed by `--info`.
    pub fn info(&self) -> ServerInfo {
        let mut capabilities = self.capabilities.clone();
        capabilities.push(cob_server_protocol::CAPABILITY_SPLIT_RUNTIME.into());
        ServerInfo {
            server_version: self.server_version.clone(),
            protocol_version: PROTOCOL_VERSION,
            platform: self.platform.clone(),
            capabilities,
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// Resolve the server host login directory reported by `host.info`.
///
/// Prefers `HOME`, then the platform home directory, then the current working
/// directory. Server core construction passes the result through
/// `Core::with_home_dir` so `--stdio`, `--daemon` and in-process test
/// connections share the same resolution order.
pub fn server_host_home() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home);
    }
    if let Some(home) = dirs::home_dir() {
        return home;
    }
    std::env::current_dir().unwrap_or_default()
}

/// Whether the connection loop should keep reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Continue,
    Close,
}

/// Topic filter of one workspace subscription. Empty topic lists subscribe
/// to every topic (`all = true`, with explicit `excluded` topics removed);
/// repeated subscriptions merge filters.
#[derive(Default)]
struct TopicFilter {
    all: bool,
    topics: HashSet<String>,
    excluded: HashSet<String>,
}

impl TopicFilter {
    fn matches(&self, topic: &str) -> bool {
        if topic == TOPIC_EVENTS_LAGGED {
            return true;
        }
        if self.all {
            !self.excluded.contains(topic)
        } else {
            self.topics.contains(topic)
        }
    }

    fn merge(&mut self, topics: Vec<String>) {
        if topics.is_empty() {
            self.all = true;
            self.topics.clear();
            self.excluded.clear();
        } else if self.all {
            for topic in topics {
                self.excluded.remove(&topic);
            }
        } else {
            self.topics.extend(topics);
        }
    }

    /// Remove listed topics and return the topics actually removed along with
    /// whether the filter now subscribes to nothing.
    fn remove(&mut self, topics: &[String]) -> (Vec<String>, bool) {
        let mut removed = Vec::new();
        if self.all {
            for topic in topics {
                if self.excluded.insert(topic.clone()) {
                    removed.push(topic.clone());
                }
            }
            (removed, false)
        } else {
            for topic in topics {
                if self.topics.remove(topic) {
                    removed.push(topic.clone());
                }
            }
            let empty = self.topics.is_empty();
            (removed, empty)
        }
    }
}

/// Shared cancellation slot understood by `cob_server_core`: a flag and an
/// optional callback installed while a cancellable search runs.
type CancelSlot = (bool, Option<Box<dyn FnOnce() + Send>>);

/// Cooperative cancellation token for one in-flight search request.
#[derive(Clone, Default)]
struct Cancellation(Arc<Mutex<CancelSlot>>);

impl Cancellation {
    fn new() -> Self {
        Self::default()
    }

    fn signal(&self) -> &Mutex<CancelSlot> {
        &self.0
    }

    /// Whether cancellation was already requested.
    fn is_cancelled(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .0
    }

    /// Mark the token cancelled and wake any search waiting on it.
    fn cancel(&self) {
        let callback = {
            let mut state = self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.0 = true;
            state.1.take()
        };
        if let Some(callback) = callback {
            callback();
        }
    }
}

/// Thread-safe cancellation table shared between a connection and its
/// transport reader.
///
/// In-flight background requests (`files.search`, `files.find`, read-only Git
/// queries and `agent.discover`) register a token by request id. A `Cancel`
/// message decoded on the reader thread flips that token immediately instead
/// of waiting for the connection loop. Cancels for ids that have not
/// registered yet are remembered and applied when the request reaches the
/// loop; cancels for unknown or already finished ids have no effect on the
/// connection.
#[derive(Clone, Default)]
pub struct CancelRegistry {
    inner: Arc<Mutex<CancelRegistryState>>,
}

#[derive(Default)]
struct CancelRegistryState {
    active: HashMap<u64, Cancellation>,
    early: HashSet<u64>,
}

impl CancelRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation of request `id`. Safe to call from any thread.
    pub fn cancel(&self, id: u64) {
        let token = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match state.active.get(&id) {
                Some(token) => Some(token.clone()),
                None => {
                    state.early.insert(id);
                    None
                }
            }
        };
        if let Some(token) = token {
            token.cancel();
        }
    }

    fn register(&self, id: u64) -> Cancellation {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let token = Cancellation::new();
        if state.early.remove(&id) {
            token.cancel();
        }
        state.active.insert(id, token.clone());
        token
    }

    // A cancelled query may outlive its id and a subsequent registration.
    fn finish_worker(&self, id: u64, token: &Cancellation) {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if state
            .active
            .get(&id)
            .is_some_and(|active| Arc::ptr_eq(&active.0, &token.0))
        {
            state.active.remove(&id);
        }
    }

    fn finish(&self, id: u64) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active.remove(&id);
        state.early.remove(&id);
    }

    /// Drop a remembered early cancel for an id that has no active background
    /// job. In-flight searches keep their entry until the worker thread
    /// finishes and calls [`Self::finish`]; cancelled pending read-only queries
    /// have their entry cleared by the connection loop.
    fn discard_early(&self, id: u64) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.active.contains_key(&id) {
            state.early.remove(&id);
        }
    }
}

/// Kind of background work tracked by [`PendingJobs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobKind {
    GitWrite,
    /// `files.search` or `files.find`: the worker cooperates through the
    /// cancellation token and reports `ErrorCode::Cancelled` when stopped.
    Search,
    /// Read-only Git query: Core cooperates with cancellation. The connection
    /// loop answers `Cancel` itself and discards the worker's late result.
    GitQuery,
    /// `agent.discover`: local agent probing runs off the connection loop, so
    /// `Cancel` is answered like a read-only query and a late result is
    /// discarded.
    AgentDiscovery,
}

impl JobKind {
    /// Whether a `Cancel` is answered immediately by the connection loop and
    /// the worker's late result is discarded.
    fn cancels_immediately(self) -> bool {
        matches!(self, Self::GitQuery | Self::AgentDiscovery)
    }
}

/// One request running on a worker thread. The response is written only by
/// the connection loop, in the order tasks are observed as finished. Dropping
/// the receiver lets the worker finish its current step and exit without
/// panicking when the connection closes.
struct PendingJob {
    id: u64,
    kind: JobKind,
    receiver: Receiver<Result<serde_json::Value, ProtocolError>>,
}

/// Table of background jobs owned by one connection.
#[derive(Default)]
struct PendingJobs {
    jobs: Vec<PendingJob>,
}

impl PendingJobs {
    fn push(&mut self, job: PendingJob) {
        self.jobs.push(job);
    }

    fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.jobs.len()
    }

    /// Write responses for finished workers and keep still-running jobs.
    fn drain_ready<W: Write>(
        &mut self,
        out: &mut W,
    ) -> Result<(), cob_server_protocol::FrameError> {
        let jobs = std::mem::take(&mut self.jobs);
        for job in jobs {
            match job.receiver.try_recv() {
                Ok(Ok(value)) if job.kind == JobKind::GitQuery => {
                    cob_server_protocol::write_git_result(out, job.id, value)?;
                }
                Ok(Ok(value)) => {
                    write_message(out, &ServerMessage::response_ok(job.id, value))?;
                }
                Ok(Err(error)) => {
                    write_message(out, &ServerMessage::response_err(job.id, error))?;
                }
                Err(TryRecvError::Empty) => {
                    self.jobs.push(job);
                }
                Err(TryRecvError::Disconnected) => {
                    write_message(
                        out,
                        &ServerMessage::response_err(
                            job.id,
                            ProtocolError::new(
                                ErrorCode::Internal,
                                "background worker terminated without a response",
                            ),
                        ),
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Cancel one pending job. A pending read-only query (Git query or agent
    /// discovery) is answered immediately with `cancelled` even during a blocking call.
    /// the job and its cancellation entry are removed so
    /// the worker's late result is dropped and never produces a second
    /// response. Pending searches stay with their cooperatively cancelled
    /// worker, and unknown or finished ids are a no-op returning `false`.
    fn cancel<W: Write>(
        &mut self,
        id: u64,
        cancel_registry: &CancelRegistry,
        out: &mut W,
    ) -> Result<bool, cob_server_protocol::FrameError> {
        let Some(position) = self
            .jobs
            .iter()
            .position(|job| job.id == id && job.kind.cancels_immediately())
        else {
            return Ok(false);
        };
        let job = self.jobs.remove(position);
        cancel_registry.cancel(id);
        cancel_registry.finish(id);
        // Drop the receiver explicitly so a late worker send fails rather
        // than queueing a result nobody will write.
        drop(job.receiver);
        write_message(
            out,
            &ServerMessage::response_err(
                id,
                ProtocolError::new(ErrorCode::Cancelled, "request cancelled"),
            ),
        )?;
        Ok(true)
    }
}

/// Whether `method` is a read-only Git query that runs on a worker thread.
fn is_git_query(method: &str) -> bool {
    matches!(
        method,
        METHOD_GIT_STATUS
            | METHOD_GIT_DIFF
            | METHOD_GIT_LOG
            | METHOD_GIT_SHOW
            | METHOD_GIT_BRANCHES
            | cob_server_protocol::METHOD_GIT_REPOSITORY
            | cob_server_protocol::METHOD_GIT_STASH_SHOW
    )
}

/// How far one connection has consumed the pushes of one attached session.
struct AttachedSession {
    session: u64,
    generation: u64,
    last_seq: u64,
    view_active: bool,
    activity: Option<(usize, bool)>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        // A failed output write can already have dropped pending receivers.
        // Take the tokens first: queued write callbacks re-enter finish().
        let active = {
            let mut state = self
                .cancel_registry
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut state.active)
        };
        for token in active.into_values() {
            token.cancel();
        }
        for info in self.file_parents.values() {
            self.core.release_file_parent(&info.id);
        }
        self.core.client_disconnected();
        for attached in self.attached_sessions.values() {
            self.core.sessions().mark_detached(attached.session);
        }
    }
}

/// State machine for one client connection.
pub struct Connection {
    chat_owner: Arc<()>,
    config: ServerConfig,
    core: Arc<Core>,
    tree_revision: Option<u64>,
    subscriptions: HashMap<String, TopicFilter>,
    file_parents: HashMap<String, cob_server_protocol::WorkspaceInfo>,
    events_rx: Option<EventStream>,
    attached_sessions: HashMap<String, AttachedSession>,
    session_stream: Option<SessionStream>,
    agent_stream: Option<AgentStream>,
    /// Highest agent `seq` already delivered to the client per session, so
    /// pushes queued before a snapshot response are not replayed.
    agent_last_seq: HashMap<String, u64>,
    event_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    cancel_registry: CancelRegistry,
    pending: PendingJobs,
    started: Instant,
    handshaked: bool,
    awaiting_pong: Option<u64>,
    ping_sent_at: Instant,
    next_ping_at: Instant,
    next_ping_id: u64,
}

impl Connection {
    pub fn new(config: ServerConfig) -> Self {
        Self::with_core(
            config,
            Arc::new(Core::new().with_home_dir(server_host_home())),
        )
    }

    /// Build a connection over an existing workspace core.
    pub fn with_core(config: ServerConfig, core: Arc<Core>) -> Self {
        let now = Instant::now();
        let interval = config.heartbeat_interval;
        core.client_connected();
        Self {
            chat_owner: Arc::new(()),
            tree_revision: None,
            config,
            core,
            subscriptions: HashMap::new(),
            file_parents: HashMap::new(),
            events_rx: None,
            attached_sessions: HashMap::new(),
            session_stream: None,
            agent_stream: None,
            agent_last_seq: HashMap::new(),
            event_wake: None,
            cancel_registry: CancelRegistry::new(),
            pending: PendingJobs::default(),
            started: now,
            handshaked: false,
            awaiting_pong: None,
            ping_sent_at: now,
            next_ping_at: now + interval,
            next_ping_id: 0,
        }
    }

    /// Workspace core backing this connection.
    pub fn core(&self) -> &Arc<Core> {
        &self.core
    }

    /// Set a callback invoked after new events are queued for this
    /// connection. Call before the first `events.subscribe`; transports use it
    /// to wake a loop blocked on input instead of polling.
    pub fn set_event_wake(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        self.event_wake = Some(Arc::new(wake));
    }

    /// Share the cancellation table that connects a transport reader to this
    /// connection. The reader calls [`CancelRegistry::cancel`] as soon as it
    /// decodes `Cancel` so an in-flight search can stop while the connection
    /// loop is still blocked in it, and a pending read-only query (Git query or
    /// agent discovery) is answered when the loop processes the frame.
    pub fn set_cancel_registry(&mut self, registry: CancelRegistry) {
        self.cancel_registry = registry;
    }

    /// Write any pending events for subscribed workspaces and topics, then any
    /// session pushes for attached sessions.
    pub fn poll_events<W: Write>(
        &mut self,
        out: &mut W,
    ) -> Result<Progress, cob_server_protocol::FrameError> {
        if let Some(events_rx) = self.events_rx.as_ref() {
            let drain = events_rx.drain();
            self.write_drain(out, drain)?;
        }
        if let Some(revision) = self.tree_revision
            && let Some(snapshot) = self.core.tree_since(revision)
        {
            self.tree_revision = Some(snapshot.revision);
            write_message(
                out,
                &ServerMessage::Event {
                    topic: cob_server_protocol::TOPIC_TREE_CHANGED.into(),
                    seq: snapshot.revision,
                    payload: serde_json::json!(snapshot),
                },
            )?;
        }
        self.poll_session_pushes(out)?;
        self.poll_agent_pushes(out)?;
        Ok(Progress::Continue)
    }

    /// Write one drained batch: matching events in order, then lag notices for
    /// subscribed workspaces (regardless of the topic filter).
    fn write_drain<W: Write>(
        &self,
        out: &mut W,
        drain: EventDrain,
    ) -> Result<Progress, cob_server_protocol::FrameError> {
        for event in drain.events {
            let Some(subscription) = self.subscriptions.get(&event.workspace_id) else {
                continue;
            };
            if !subscription.matches(&event.record.topic) {
                continue;
            }
            write_message(
                out,
                &ServerMessage::Event {
                    topic: event.record.topic,
                    seq: event.record.seq,
                    payload: event.record.payload,
                },
            )?;
        }
        for lag in drain.lagged {
            if !self.subscriptions.contains_key(&lag.workspace_id) {
                continue;
            }
            write_lagged_event(out, &lag)?;
        }
        Ok(Progress::Continue)
    }

    fn ensure_event_stream(&mut self) {
        if self.events_rx.is_some() {
            return;
        }
        self.events_rx = Some(match &self.event_wake {
            Some(wake) => self.core.event_stream_with_wake(wake.clone()),
            None => self.core.event_stream(),
        });
    }

    fn ensure_session_stream(&mut self) {
        if self.session_stream.is_some() {
            return;
        }
        self.session_stream = Some(match &self.event_wake {
            Some(wake) => self.core.sessions().session_stream_with_wake(wake.clone()),
            None => self.core.sessions().session_stream(),
        });
    }

    fn ensure_agent_stream(&mut self) {
        if self.agent_stream.is_some() {
            return;
        }
        self.agent_stream = Some(match &self.event_wake {
            Some(wake) => self.core.agents().agent_stream_with_wake(wake.clone()),
            None => self.core.agents().agent_stream(),
        });
    }

    pub fn is_handshaked(&self) -> bool {
        self.handshaked
    }

    /// Handle one decoded client message, then write any background job
    /// responses that are already ready.
    pub fn on_message<W: Write>(
        &mut self,
        message: ClientMessage,
        out: &mut W,
    ) -> Result<Progress, cob_server_protocol::FrameError> {
        let progress = self.handle_message(message, out)?;
        if progress == Progress::Continue {
            self.pending.drain_ready(out)?;
        }
        Ok(progress)
    }

    fn handle_message<W: Write>(
        &mut self,
        message: ClientMessage,
        out: &mut W,
    ) -> Result<Progress, cob_server_protocol::FrameError> {
        match message {
            ClientMessage::Hello {
                protocol_version,
                client_version: _,
                capabilities: _,
            } => self.on_hello(protocol_version, out),
            ClientMessage::Request { id, method, params } => {
                if !self.handshaked {
                    return self.protocol_error(
                        out,
                        ErrorCode::HandshakeRequired,
                        "send hello first",
                    );
                }
                if let Some((response, progress)) = self.runtime_request(id, &method, &params) {
                    self.cancel_registry.finish(id);
                    write_message(out, &response)?;
                    return Ok(progress);
                }
                if method == cob_server_protocol::METHOD_UPGRADE_WHEN_IDLE
                    && self.config.capabilities.contains(&method)
                {
                    let ready = self.core.request_idle_upgrade() && self.pending.jobs.is_empty();
                    self.cancel_registry.finish(id);
                    write_message(out, &ServerMessage::response_ok(id, ready.into()))?;
                    return Ok(if ready {
                        Progress::Close
                    } else {
                        Progress::Continue
                    });
                }
                if let Some(response) = self.handle_request(id, &method, &params) {
                    // Any early-cancel entry for this id is stale once the
                    // request has finished synchronously; drop it so the
                    // registry never retains finished/unknown ids. Deferred
                    // jobs are cleaned up by their worker thread.
                    self.cancel_registry.finish(id);
                    write_message(out, &response)?;
                }
                Ok(Progress::Continue)
            }
            ClientMessage::Cancel { id } => {
                if !self.handshaked {
                    self.cancel_registry.discard_early(id);
                    return self.protocol_error(
                        out,
                        ErrorCode::HandshakeRequired,
                        "send hello first",
                    );
                }
                // The reader thread already flipped any active token. A
                // pending read-only query (Git query or agent discovery) may
                // still be in a blocking call, so the loop writes `cancelled`
                // now and drops the job; its late worker result is discarded.
                // A queued write completes via its cancellation callback.
                if self
                    .pending
                    .jobs
                    .iter()
                    .any(|job| job.id == id && job.kind == JobKind::GitWrite)
                {
                    self.cancel_registry.cancel(id);
                }
                self.pending.cancel(id, &self.cancel_registry, out)?;
                // The request frame for this id (if any) preceded this message
                // in stream order, so an entry with no active job belongs to
                // an unknown or finished id; discard it to keep the registry
                // bounded while leaving in-flight searches to their worker.
                self.cancel_registry.discard_early(id);
                Ok(Progress::Continue)
            }
            ClientMessage::Ping { id } => {
                if !self.handshaked {
                    return self.protocol_error(
                        out,
                        ErrorCode::HandshakeRequired,
                        "send hello first",
                    );
                }
                write_message(out, &ServerMessage::Pong { id })?;
                Ok(Progress::Continue)
            }
            ClientMessage::Pong { id } => {
                if self.awaiting_pong == Some(id) {
                    self.awaiting_pong = None;
                    let interval = self.config.heartbeat_interval;
                    self.next_ping_at = Instant::now() + interval;
                }
                Ok(Progress::Continue)
            }
            ClientMessage::Goodbye => {
                write_message(out, &ServerMessage::Goodbye)?;
                Ok(Progress::Close)
            }
        }
    }

    /// Periodic work: write finished background job responses, send
    /// heartbeat pings, and detect missed pongs.
    pub fn on_tick<W: Write>(
        &mut self,
        now: Instant,
        out: &mut W,
    ) -> Result<Progress, cob_server_protocol::FrameError> {
        self.pending.drain_ready(out)?;
        let interval = self.config.heartbeat_interval;
        if !self.handshaked || interval.is_zero() {
            return Ok(Progress::Continue);
        }
        if self.awaiting_pong.is_some() {
            let timeout = interval.saturating_mul(HEARTBEAT_MISS_LIMIT);
            if now.saturating_duration_since(self.ping_sent_at) >= timeout {
                return self.protocol_abort(
                    out,
                    ErrorCode::HeartbeatTimeout,
                    "client stopped answering pings",
                );
            }
            return Ok(Progress::Continue);
        }
        if now >= self.next_ping_at {
            self.next_ping_id += 1;
            let id = self.next_ping_id;
            write_message(out, &ServerMessage::Ping { id })?;
            self.awaiting_pong = Some(id);
            self.ping_sent_at = now;
            self.next_ping_at = now + interval;
        }
        Ok(Progress::Continue)
    }

    /// How long a transport loop may wait before calling [`Self::on_tick`].
    pub fn next_tick_in(&self, now: Instant) -> Duration {
        let interval = self.config.heartbeat_interval;
        let heartbeat = if !self.handshaked || interval.is_zero() {
            // No timer is active; an idle connection waits for frames or the
            // event wake callback.
            Duration::from_secs(3600)
        } else if self.awaiting_pong.is_some() {
            let deadline = self
                .ping_sent_at
                .checked_add(interval.saturating_mul(HEARTBEAT_MISS_LIMIT))
                .unwrap_or(now);
            deadline.saturating_duration_since(now)
        } else {
            self.next_ping_at.saturating_duration_since(now)
        };
        let heartbeat = if self.tree_revision.is_some() {
            heartbeat.min(Duration::from_millis(250))
        } else {
            heartbeat
        };
        if self.pending.is_empty() {
            heartbeat
        } else {
            // Poll for finished background jobs promptly; this also lets the
            // loop serve heartbeats while a job is still running.
            heartbeat.min(PENDING_POLL_INTERVAL)
        }
    }

    fn on_hello<W: Write>(
        &mut self,
        protocol_version: u32,
        out: &mut W,
    ) -> Result<Progress, cob_server_protocol::FrameError> {
        if self.handshaked {
            return self.protocol_abort(
                out,
                ErrorCode::AlreadyInitialized,
                "hello was already sent",
            );
        }
        if self.core.is_stopping() {
            return self.protocol_abort(out, ErrorCode::Conflict, "Service is stopping");
        }
        if protocol_version != PROTOCOL_VERSION {
            return self.protocol_abort(
                out,
                ErrorCode::UnsupportedProtocol,
                &format!(
                    "client protocol {protocol_version} is not supported (server uses {PROTOCOL_VERSION})"
                ),
            );
        }
        let welcome = ServerMessage::Welcome {
            protocol_version: PROTOCOL_VERSION,
            server_version: self.config.server_version.clone(),
            platform: self.config.platform.clone(),
            capabilities: self.config.capabilities.clone(),
            heartbeat_interval_ms: self.config.heartbeat_interval.as_millis() as u64,
        };
        write_message(out, &welcome)?;
        self.handshaked = true;
        let now = Instant::now();
        self.next_ping_at = now + self.config.heartbeat_interval;
        Ok(Progress::Continue)
    }

    /// Dispatch one request. Returns `None` when the work was handed to a
    /// background worker; the response is written later when the worker
    /// finishes.
    fn handle_request(
        &mut self,
        id: u64,
        method: &str,
        params: &serde_json::Value,
    ) -> Option<ServerMessage> {
        match method {
            CAPABILITY_HEALTH => {
                let uptime_ms = self.started.elapsed().as_millis() as u64;
                let result = HealthResult::ok(
                    self.config.server_version.clone(),
                    self.config.platform.clone(),
                    uptime_ms,
                );
                Some(match serde_json::to_value(result) {
                    Ok(value) => ServerMessage::response_ok(id, value),
                    Err(error) => ServerMessage::response_err(
                        id,
                        ProtocolError::new(ErrorCode::Internal, error.to_string()),
                    ),
                })
            }
            CAPABILITY_ECHO => Some(match echo_payload(params) {
                Ok(payload) => {
                    ServerMessage::response_ok(id, serde_json::json!({ "payload": payload }))
                }
                Err(error) => ServerMessage::response_err(id, error),
            }),
            cob_server_protocol::METHOD_FILES_OPEN_PARENT => {
                let params: cob_server_protocol::OpenWorkspaceParams =
                    match parse_session_params(id, params) {
                        Ok(params) => params,
                        Err(response) => return Some(response),
                    };
                let result = match self.file_parents.entry(params.root) {
                    std::collections::hash_map::Entry::Occupied(entry) => Ok(entry.get().clone()),
                    std::collections::hash_map::Entry::Vacant(entry) => self
                        .core
                        .open_file_parent(entry.key())
                        .map(|info| entry.insert(info).clone())
                        .map_err(ProtocolError::from),
                };
                Some(session_result(id, result))
            }
            METHOD_EVENTS_SUBSCRIBE => Some(self.subscribe_events(id, params)),
            METHOD_EVENTS_UNSUBSCRIBE => Some(self.unsubscribe_events(id, params)),
            METHOD_SESSION_CREATE => Some(self.create_session(id, params)),
            METHOD_SESSION_LIST => Some(self.list_sessions(id)),
            METHOD_SESSION_ATTACH => Some(self.attach_session(id, params)),
            METHOD_SESSION_DETACH => Some(self.detach_session(id, params)),
            METHOD_SESSION_CLOSE => Some(self.close_session(id, params)),
            METHOD_SESSION_INPUT => Some(self.session_input(id, params)),
            METHOD_SESSION_RESIZE => Some(self.session_resize(id, params)),
            METHOD_SESSION_ACK => Some(self.session_ack(id, params)),
            METHOD_SESSION_SET_PALETTE => Some(self.session_set_palette(id, params)),
            METHOD_TERMINAL_SNAPSHOT => Some(self.terminal_snapshot(id, params)),
            cob_server_protocol::METHOD_TERMINAL_VIEW => Some(self.terminal_view(id, params)),
            METHOD_AGENT_LIST => Some(self.agent_list(id)),
            METHOD_AGENT_SNAPSHOT => Some(self.agent_snapshot(id, params)),
            METHOD_AGENT_RESPOND => Some(self.agent_respond(id, params)),
            METHOD_AGENT_SEEN => Some(self.agent_seen(id, params)),
            other if other == METHOD_FILES_SEARCH || other == METHOD_FILES_FIND => {
                self.spawn_search(id, other, params);
                None
            }
            other if other == METHOD_AGENT_DISCOVER => {
                self.spawn_agent_discovery(id, params);
                None
            }
            other if is_git_query(other) => {
                self.spawn_git_query(id, other, params);
                None
            }
            other if Core::is_git_write(other) => {
                let token = self.cancel_registry.register(id);
                let registry = self.cancel_registry.clone();
                let (tx, receiver) = mpsc::channel();
                if let Err(error) =
                    self.core
                        .enqueue_git_write(other, params, token.0, move |result| {
                            registry.finish(id);
                            let _ = tx.send(result);
                        })
                {
                    return Some(ServerMessage::response_err(id, error));
                }
                self.pending.push(PendingJob {
                    id,
                    kind: JobKind::GitWrite,
                    receiver,
                });
                None
            }
            cob_server_protocol::METHOD_TREE_ATTACH => Some(match self.core.call(method, params) {
                Ok(value) => {
                    self.tree_revision = value["revision"].as_u64();
                    ServerMessage::response_ok(id, value)
                }
                Err(error) => ServerMessage::response_err(id, error),
            }),
            other => Some(match self.core.call(other, params) {
                Ok(value) => ServerMessage::response_ok(id, value),
                Err(error) => ServerMessage::response_err(id, error),
            }),
        }
    }

    /// Run a cancellable search on its own worker thread. The connection
    /// thread stays free to serve other requests, pings, and heartbeats.
    fn spawn_search(&mut self, id: u64, method: &str, params: &serde_json::Value) {
        let core = Arc::clone(&self.core);
        let method = method.to_string();
        let params = params.clone();
        self.spawn_job(id, JobKind::Search, move |token| {
            core.call_cancellable(&method, &params, Some(token.signal()))
        });
    }

    /// Run `agent.discover` on its own worker thread so version probing never
    /// blocks the connection loop or heartbeats. Like a read-only Git query, a
    /// cancel that arrived before the worker started skips discovery; a cancel
    /// while it runs is answered by the connection loop and the late result is
    /// dropped.
    fn spawn_agent_discovery(&mut self, id: u64, params: &serde_json::Value) {
        let core = Arc::clone(&self.core);
        let params = params.clone();
        self.spawn_job(id, JobKind::AgentDiscovery, move |token| {
            if token.is_cancelled() {
                return Err(ProtocolError::new(
                    ErrorCode::Cancelled,
                    "request cancelled",
                ));
            }
            core.call(METHOD_AGENT_DISCOVER, &params)
        });
    }

    fn spawn_git_query(&mut self, id: u64, method: &str, params: &serde_json::Value) {
        let core = Arc::clone(&self.core);
        let method = method.to_string();
        let params = params.clone();
        self.spawn_job(id, JobKind::GitQuery, move |token| {
            core.call_cancellable(&method, &params, Some(token.signal()))
        });
    }

    /// Spawn one background worker. Registration happens before spawning so a
    /// cancel already seen by the reader thread is observed as pre-cancelled.
    /// The worker clears its registry entry when done; only the connection
    /// loop writes responses. There is deliberately no cap on concurrent
    /// workers; each is a plain OS thread that exits once its work completes.
    fn spawn_job<F>(&mut self, id: u64, kind: JobKind, run: F)
    where
        F: FnOnce(Cancellation) -> Result<serde_json::Value, ProtocolError> + Send + 'static,
    {
        let token = self.cancel_registry.register(id);
        let registry = self.cancel_registry.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = run(token.clone());
            registry.finish_worker(id, &token);
            // The connection may already be gone or have answered Cancelled
            // itself; dropping the receiver is the normal way a job is
            // abandoned on close or cancel.
            let _ = tx.send(result);
        });
        self.pending.push(PendingJob {
            id,
            kind,
            receiver: rx,
        });
    }

    fn subscribe_events(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SubscribeEventsParams = match serde_json::from_value(params.clone()) {
            Ok(params) => params,
            Err(error) => {
                return ServerMessage::response_err(
                    id,
                    ProtocolError::new(
                        ErrorCode::InvalidParams,
                        format!("invalid subscribe parameters: {error}"),
                    ),
                );
            }
        };
        match self.core.workspace_position(&params.workspace_id) {
            Ok((generation, seq)) => {
                let result = SubscribeEventsResult {
                    workspace_id: params.workspace_id.clone(),
                    generation,
                    seq,
                };
                match serde_json::to_value(result) {
                    Ok(value) => {
                        self.ensure_event_stream();
                        self.subscriptions
                            .entry(params.workspace_id)
                            .or_default()
                            .merge(params.topics);
                        ServerMessage::response_ok(id, value)
                    }
                    Err(error) => ServerMessage::response_err(
                        id,
                        ProtocolError::new(ErrorCode::Internal, error.to_string()),
                    ),
                }
            }
            Err(error) => ServerMessage::response_err(id, error.into_protocol()),
        }
    }

    fn unsubscribe_events(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: UnsubscribeEventsParams = match serde_json::from_value(params.clone()) {
            Ok(params) => params,
            Err(error) => {
                return ServerMessage::response_err(
                    id,
                    ProtocolError::new(
                        ErrorCode::InvalidParams,
                        format!("invalid unsubscribe parameters: {error}"),
                    ),
                );
            }
        };
        let (unsubscribed, removed_topics) = if params.topics.is_empty() {
            (
                self.subscriptions.remove(&params.workspace_id).is_some(),
                Vec::new(),
            )
        } else {
            let mut removed = Vec::new();
            let mut empty = false;
            if let Some(filter) = self.subscriptions.get_mut(&params.workspace_id) {
                let outcome = filter.remove(&params.topics);
                removed = outcome.0;
                empty = outcome.1;
            }
            if empty {
                self.subscriptions.remove(&params.workspace_id);
            }
            (empty, removed)
        };
        if self.subscriptions.is_empty() {
            // Drop the event stream so the broadcast stops queueing events
            // (and waking this connection) until it subscribes again.
            self.events_rx = None;
        }
        let result = UnsubscribeEventsResult {
            workspace_id: params.workspace_id,
            unsubscribed,
            removed_topics,
        };
        match serde_json::to_value(result) {
            Ok(value) => ServerMessage::response_ok(id, value),
            Err(error) => ServerMessage::response_err(
                id,
                ProtocolError::new(ErrorCode::Internal, error.to_string()),
            ),
        }
    }

    fn create_session(&self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let launch: SessionLaunch = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        if launch.control.is_some()
            && !self
                .config
                .capabilities
                .iter()
                .any(|c| c == cob_server_protocol::CAPABILITY_LOCAL)
        {
            return ServerMessage::response_err(
                id,
                ProtocolError::new(
                    ErrorCode::InvalidParams,
                    "local control requires desktop IPC",
                ),
            );
        }
        session_result(
            id,
            self.core
                .sessions()
                .create_with_control(&launch.params, launch.control)
                .map_err(ProtocolError::from),
        )
    }

    fn terminal_view(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: cob_server_protocol::TerminalViewParams = match parse_session_params(id, params)
        {
            Ok(params) => params,
            Err(response) => return response,
        };
        let Some(attached) = self.attached_sessions.get_mut(&params.session_id) else {
            return ServerMessage::response_err(
                id,
                ProtocolError::new(
                    ErrorCode::NotFound,
                    "terminal view requires an attached session",
                ),
            );
        };
        attached.view_active = true;
        session_result(
            id,
            self.core
                .sessions()
                .terminal_view(attached.session, params.action)
                .map_err(ProtocolError::from),
        )
    }

    fn list_sessions(&self, id: u64) -> ServerMessage {
        session_result(id, Ok(self.core.sessions().list_sessions()))
    }

    fn attach_session(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionAttachParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        // Subscribe before attaching so pushes published while the attach
        // result is built are queued and can be filtered by sequence.
        self.ensure_session_stream();
        match self.core.sessions().attach(session_id, &params) {
            Ok(result) => {
                let previous = self.attached_sessions.insert(
                    result.session.session_id.clone(),
                    AttachedSession {
                        session: session_id,
                        generation: result.generation,
                        last_seq: result.seq,
                        view_active: false,
                        activity: None,
                    },
                );
                if previous.is_none() {
                    let _ = self.core.sessions().mark_attached(session_id);
                }
                session_result(id, Ok(result))
            }
            Err(error) => {
                if self.attached_sessions.is_empty() {
                    self.session_stream = None;
                }
                ServerMessage::response_err(id, error.into())
            }
        }
    }

    fn detach_session(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionDetachParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        if self.core.sessions().get(session_id).is_none() {
            return ServerMessage::response_err(id, session_not_found(session_id));
        }
        if let Some(attached) = self.attached_sessions.remove(&session_id.to_string()) {
            self.core.sessions().mark_detached(attached.session);
        }
        if self.attached_sessions.is_empty() {
            self.session_stream = None;
        }
        session_result(id, Ok(OperationResult::ok()))
    }

    fn close_session(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionCloseParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        match self.core.sessions().close(session_id) {
            Ok(()) => {
                self.attached_sessions.remove(&session_id.to_string());
                if self.attached_sessions.is_empty() {
                    self.session_stream = None;
                }
                session_result(id, Ok(OperationResult::ok()))
            }
            Err(error) => ServerMessage::response_err(id, error.into()),
        }
    }

    fn session_input(&self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionInputParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        let result = self
            .core
            .sessions()
            .input(session_id, &params.input)
            .map(|()| OperationResult::ok())
            .map_err(ProtocolError::from);
        session_result(id, result)
    }

    fn session_resize(&self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionResizeParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        let result = self
            .core
            .sessions()
            .resize(session_id, params.cols, params.rows)
            .map(|()| OperationResult::ok())
            .map_err(ProtocolError::from);
        session_result(id, result)
    }

    fn session_ack(&self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionAckParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        let result = self
            .core
            .sessions()
            .ack(session_id, params.seq)
            .map(|()| OperationResult::ok())
            .map_err(ProtocolError::from);
        session_result(id, result)
    }

    fn session_set_palette(&self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: SessionSetPaletteParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        let result = self
            .core
            .sessions()
            .set_palette(session_id, params.palette)
            .map(|()| OperationResult::ok())
            .map_err(ProtocolError::from);
        session_result(id, result)
    }

    fn terminal_snapshot(&self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: TerminalSnapshotParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        let result = self
            .core
            .sessions()
            .snapshot(session_id)
            .map_err(ProtocolError::from);
        session_result(id, result)
    }

    fn agent_list(&mut self, id: u64) -> ServerMessage {
        self.ensure_agent_stream();
        let result = self.core.agents().list();
        self.note_agent_snapshots(&result.agents);
        session_result(id, Ok(result))
    }

    fn agent_snapshot(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: AgentSnapshotParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        self.ensure_agent_stream();
        match self.core.agents().snapshot(session_id) {
            Ok(snapshot) => {
                self.note_agent_snapshot(&snapshot);
                session_result(id, Ok(snapshot))
            }
            Err(error) => ServerMessage::response_err(id, error.into()),
        }
    }

    fn agent_respond(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: AgentRespondParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        self.ensure_agent_stream();
        let resolved =
            self.core
                .sessions()
                .respond_agent(session_id, &params.interaction_id, &params.input);
        // The resulting snapshot is also delivered as an `agent.changed` push,
        // so do not advance the delivered cursor for the RPC response.
        let result = resolved.map(|snapshot| AgentRespondResult { snapshot });
        session_result(id, result)
    }

    fn agent_seen(&mut self, id: u64, params: &serde_json::Value) -> ServerMessage {
        let params: AgentSnapshotParams = match parse_session_params(id, params) {
            Ok(params) => params,
            Err(response) => return response,
        };
        let session_id = match parse_session_id(&params.session_id) {
            Ok(session_id) => session_id,
            Err(error) => return ServerMessage::response_err(id, error),
        };
        self.ensure_agent_stream();
        let result = self
            .core
            .sessions()
            .mark_seen(session_id)
            .map(|()| OperationResult::ok())
            .map_err(ProtocolError::from);
        session_result(id, result)
    }

    fn note_agent_snapshot(&mut self, snapshot: &AgentSnapshot) {
        let last = self
            .agent_last_seq
            .entry(snapshot.session_id.clone())
            .or_insert(0);
        if snapshot.seq > *last {
            *last = snapshot.seq;
        }
    }

    fn note_agent_snapshots(&mut self, snapshots: &[AgentSnapshot]) {
        for snapshot in snapshots {
            self.note_agent_snapshot(snapshot);
        }
    }

    /// Drain agent snapshot pushes and write one `agent.changed` frame per
    /// push. A lagged session is resynchronised from its current complete
    /// snapshot; clients may also re-fetch via `agent.snapshot`.
    fn poll_agent_pushes<W: Write>(
        &mut self,
        out: &mut W,
    ) -> Result<(), cob_server_protocol::FrameError> {
        let drain = match self.agent_stream.as_ref() {
            Some(stream) => stream.drain(),
            None => return Ok(()),
        };
        if drain.pushes.is_empty() && drain.lagged.is_empty() {
            return Ok(());
        }
        for session_id in drain.lagged {
            let Ok(id) = session_id.parse::<u64>() else {
                continue;
            };
            if let Ok(snapshot) = self.core.agents().snapshot(id) {
                let envelope = AgentChangedEnvelope {
                    session_id: snapshot.session_id.clone(),
                    seq: snapshot.seq,
                    snapshot,
                };
                self.write_agent_envelope(&envelope, out)?;
            }
        }
        for envelope in drain.pushes {
            self.write_agent_envelope(&envelope, out)?;
        }
        Ok(())
    }

    fn write_agent_envelope<W: Write>(
        &mut self,
        envelope: &AgentChangedEnvelope,
        out: &mut W,
    ) -> Result<(), cob_server_protocol::FrameError> {
        let last = self
            .agent_last_seq
            .get(&envelope.session_id)
            .copied()
            .unwrap_or(0);
        if envelope.seq <= last {
            return Ok(());
        }
        self.agent_last_seq
            .insert(envelope.session_id.clone(), envelope.seq);
        let payload = serde_json::to_value(envelope).unwrap_or(serde_json::Value::Null);
        write_message(
            out,
            &ServerMessage::Event {
                topic: TOPIC_AGENT_CHANGED.to_string(),
                seq: envelope.seq,
                payload,
            },
        )
    }

    /// Drain session pushes for attached sessions and write one event frame
    /// per push. Deltas that skip a sequence or generation are resynchronised
    /// from a fresh authoritative snapshot instead of being forwarded.
    fn poll_session_pushes<W: Write>(
        &mut self,
        out: &mut W,
    ) -> Result<(), cob_server_protocol::FrameError> {
        let drain = match self.session_stream.as_ref() {
            Some(stream) => stream.drain(),
            None => return Ok(()),
        };
        // Process inspection is done by the actor's existing watcher. Only
        // publish changed observations, and only to clients using the new API.
        for (id, attachment) in &mut self.attached_sessions {
            if !attachment.view_active {
                continue;
            }
            let Some(handle) = self.core.sessions().get(attachment.session) else {
                continue;
            };
            let activity = handle.process_activity();
            let value = (activity.running_processes, activity.observed);
            if attachment.activity.replace(value) != Some(value) {
                write_message(
                    out,
                    &ServerMessage::Event {
                        topic: cob_server_protocol::TOPIC_SESSION_EVENT.into(),
                        seq: attachment.last_seq,
                        payload: serde_json::json!(cob_server_protocol::SessionEventEnvelope {
                            session_id: id.clone(),
                            event: cob_server_protocol::SessionEventDto::Activity {
                                running_processes: value.0,
                                observed: value.1,
                            },
                        }),
                    },
                )?;
            }
        }
        if drain.pushes.is_empty() && drain.lagged.is_empty() {
            return Ok(());
        }
        for session_id in drain.lagged {
            if self.attached_sessions.contains_key(&session_id) {
                self.resync_session(&session_id, out)?;
            }
        }
        for push in drain.pushes {
            self.apply_session_push(push, out)?;
        }
        Ok(())
    }

    fn apply_session_push<W: Write>(
        &mut self,
        push: SessionPush,
        out: &mut W,
    ) -> Result<(), cob_server_protocol::FrameError> {
        let topic = push.topic().to_string();
        match &push.kind {
            SessionPushKind::Delta(envelope) => {
                let resync = match self.attached_sessions.get_mut(&push.session_id) {
                    Some(attached) => {
                        if envelope.generation != attached.generation
                            || envelope.seq <= attached.last_seq
                        {
                            return Ok(());
                        }
                        if envelope.seq != attached.last_seq + 1 {
                            true
                        } else {
                            attached.last_seq = envelope.seq;
                            false
                        }
                    }
                    None => return Ok(()),
                };
                if resync {
                    return self.resync_session(&push.session_id, out);
                }
                let payload = push.payload().unwrap_or(serde_json::Value::Null);
                write_message(
                    out,
                    &ServerMessage::Event {
                        topic,
                        seq: envelope.seq,
                        payload,
                    },
                )?;
            }
            SessionPushKind::Snapshot(result) => {
                let Some(attached) = self.attached_sessions.get_mut(&push.session_id) else {
                    return Ok(());
                };
                if result.generation < attached.generation
                    || (result.generation == attached.generation && result.seq <= attached.last_seq)
                {
                    return Ok(());
                }
                attached.generation = result.generation;
                attached.last_seq = result.seq;
                let payload = push.payload().unwrap_or(serde_json::Value::Null);
                write_message(
                    out,
                    &ServerMessage::Event {
                        topic,
                        seq: result.seq,
                        payload,
                    },
                )?;
            }
            SessionPushKind::Event(_) => {
                if !self.attached_sessions.contains_key(&push.session_id) {
                    return Ok(());
                }
                let payload = push.payload().unwrap_or(serde_json::Value::Null);
                write_message(
                    out,
                    &ServerMessage::Event {
                        topic,
                        seq: push.seq,
                        payload,
                    },
                )?;
            }
        }
        Ok(())
    }

    /// Send the current authoritative snapshot to one attached session.
    fn resync_session<W: Write>(
        &mut self,
        session_id: &str,
        out: &mut W,
    ) -> Result<(), cob_server_protocol::FrameError> {
        let Ok(id) = session_id.parse::<u64>() else {
            return Ok(());
        };
        let Some(result) = self.core.sessions().try_snapshot(id) else {
            return Ok(());
        };
        let Some(attached) = self.attached_sessions.get_mut(session_id) else {
            return Ok(());
        };
        if result.generation < attached.generation
            || (result.generation == attached.generation && result.seq <= attached.last_seq)
        {
            return Ok(());
        }
        attached.generation = result.generation;
        attached.last_seq = result.seq;
        let envelope = TerminalSnapshotEnvelope {
            session_id: session_id.to_string(),
            generation: result.generation,
            seq: result.seq,
            snapshot: result.snapshot,
        };
        let payload = serde_json::to_value(&envelope).unwrap_or(serde_json::Value::Null);
        write_message(
            out,
            &ServerMessage::Event {
                topic: TOPIC_TERMINAL_SNAPSHOT.to_string(),
                seq: envelope.seq,
                payload,
            },
        )
    }

    fn protocol_error<W: Write>(
        &self,
        out: &mut W,
        code: ErrorCode,
        message: &str,
    ) -> Result<Progress, cob_server_protocol::FrameError> {
        write_message(
            out,
            &ServerMessage::Error {
                error: ProtocolError::new(code, message),
            },
        )?;
        Ok(Progress::Close)
    }

    fn protocol_abort<W: Write>(
        &self,
        out: &mut W,
        code: ErrorCode,
        message: &str,
    ) -> Result<Progress, cob_server_protocol::FrameError> {
        self.protocol_error(out, code, message)
    }
}

/// Parse one request payload as a typed session DTO, mapping failures to
/// `invalid_params` responses.
fn parse_session_params<T: serde::de::DeserializeOwned>(
    id: u64,
    params: &serde_json::Value,
) -> Result<T, ServerMessage> {
    serde_json::from_value(params.clone()).map_err(|error| {
        ServerMessage::response_err(
            id,
            ProtocolError::new(
                ErrorCode::InvalidParams,
                format!("invalid parameters: {error}"),
            ),
        )
    })
}

/// Encode one session RPC result or error as a response message.
fn session_result<T: serde::Serialize>(id: u64, result: Result<T, ProtocolError>) -> ServerMessage {
    match result {
        Ok(value) => match serde_json::to_value(value) {
            Ok(value) => ServerMessage::response_ok(id, value),
            Err(error) => ServerMessage::response_err(
                id,
                ProtocolError::new(ErrorCode::Internal, error.to_string()),
            ),
        },
        Err(error) => ServerMessage::response_err(id, error),
    }
}

fn parse_session_id(session_id: &str) -> Result<u64, ProtocolError> {
    session_id.parse::<u64>().map_err(|_| {
        ProtocolError::new(
            ErrorCode::NotFound,
            format!("session not found: {session_id}"),
        )
    })
}

fn session_not_found(session_id: u64) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::NotFound,
        format!("session not found: {session_id}"),
    )
}

/// Encode one lag notice as an `events.lagged` event frame.
fn write_lagged_event<W: Write>(
    out: &mut W,
    lag: &LaggedEvents,
) -> Result<(), cob_server_protocol::FrameError> {
    let payload = EventsLaggedPayload {
        workspace_id: lag.workspace_id.clone(),
        dropped: lag.dropped,
        seq: lag.seq,
    };
    write_message(
        out,
        &ServerMessage::Event {
            topic: TOPIC_EVENTS_LAGGED.to_string(),
            seq: lag.seq,
            payload: serde_json::to_value(payload).unwrap_or(serde_json::Value::Null),
        },
    )
}

/// Serve one blocking connection without heartbeat timers. Used by tests and
/// simple transports; the stdio binary drives [`Connection`] itself so it can
/// interleave heartbeats with reads.
pub fn run_blocking<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    config: ServerConfig,
) -> Result<(), cob_server_protocol::FrameError> {
    let mut connection = Connection::new(config);
    loop {
        let frame = match cob_server_protocol::read_frame(reader)? {
            Some(frame) => frame,
            None => break,
        };
        let message = match decode::<ClientMessage>(&frame) {
            Ok(message) => message,
            Err(error) => {
                write_message(writer, &ServerMessage::Error { error })?;
                continue;
            }
        };
        if connection.on_message(message, writer)? == Progress::Close {
            break;
        }
        // `run_blocking` has no selector to wake on worker completion, so it
        // finishes pending background jobs before reading the next frame; this
        // keeps its responses ordered like the former synchronous execution.
        while !connection.pending.is_empty() {
            std::thread::sleep(Duration::from_millis(2));
            connection.pending.drain_ready(writer)?;
        }
        if connection.poll_events(writer)? == Progress::Close {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
