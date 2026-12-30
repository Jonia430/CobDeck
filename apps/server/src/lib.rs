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
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::io::Cursor;

    fn config() -> ServerConfig {
        ServerConfig {
            server_version: "9.9.9".into(),
            platform: PlatformInfo {
                os: "linux".into(),
                arch: "x86_64".into(),
            },
            capabilities: vec![CAPABILITY_HEALTH.into(), CAPABILITY_ECHO.into()],
            heartbeat_interval: Duration::from_millis(100),
            session_idle_ttl_secs: DEFAULT_SESSION_IDLE_TTL_SECS,
        }
    }

    fn hello() -> ClientMessage {
        ClientMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client_version: "0.2.4".into(),
            capabilities: vec![],
        }
    }

    fn messages(out: &[u8]) -> Vec<ServerMessage> {
        let mut reader = Cursor::new(out.to_vec());
        let mut result = Vec::new();
        while let Some(frame) = cob_server_protocol::read_frame(&mut reader).unwrap() {
            result.push(decode::<ServerMessage>(&frame).unwrap());
        }
        result
    }

    #[test]
    fn handshake_then_health_and_echo() {
        let input = [
            hello(),
            ClientMessage::Request {
                id: 1,
                method: "health".into(),
                params: json!({}),
            },
            ClientMessage::Request {
                id: 2,
                method: "echo".into(),
                params: cob_server_protocol::echo_params(json!({"a": 1})),
            },
            ClientMessage::Goodbye,
        ];
        let mut wire = Vec::new();
        for message in &input {
            write_message(&mut wire, message).unwrap();
        }
        let mut output = Vec::new();
        run_blocking(&mut Cursor::new(wire), &mut output, config()).unwrap();
        let replies = messages(&output);
        assert_eq!(replies.len(), 4);
        match &replies[0] {
            ServerMessage::Welcome {
                protocol_version,
                server_version,
                platform,
                capabilities,
                heartbeat_interval_ms,
            } => {
                assert_eq!(*protocol_version, PROTOCOL_VERSION);
                assert_eq!(server_version, "9.9.9");
                assert_eq!(platform.os, "linux");
                assert_eq!(
                    capabilities,
                    &vec!["health".to_string(), "echo".to_string()]
                );
                assert_eq!(*heartbeat_interval_ms, 100);
            }
            other => panic!("expected welcome, got {other:?}"),
        }
        match &replies[1] {
            ServerMessage::Response {
                id: 1,
                result: Some(result),
                error: None,
            } => {
                let health: HealthResult = serde_json::from_value(result.clone()).unwrap();
                assert_eq!(health.status, "ok");
                assert_eq!(health.server_version, "9.9.9");
                assert_eq!(health.protocol_version, PROTOCOL_VERSION);
            }
            other => panic!("expected health response, got {other:?}"),
        }
        match &replies[2] {
            ServerMessage::Response {
                id: 2,
                result: Some(result),
                error: None,
            } => {
                assert_eq!(
                    cob_server_protocol::echo_payload(result).unwrap(),
                    json!({"a": 1})
                );
            }
            other => panic!("expected echo response, got {other:?}"),
        }
        assert_eq!(replies[3], ServerMessage::Goodbye);
    }

    #[test]
    fn request_before_hello_is_rejected_and_closes() {
        let mut out = Vec::new();
        let mut connection = Connection::new(config());
        let progress = connection
            .on_message(
                ClientMessage::Request {
                    id: 1,
                    method: "health".into(),
                    params: Value::Null,
                },
                &mut out,
            )
            .unwrap();
        assert_eq!(progress, Progress::Close);
        match &messages(&out)[0] {
            ServerMessage::Error { error } => assert_eq!(error.code, ErrorCode::HandshakeRequired),
            other => panic!("expected error, got {other:?}"),
        }
    }

    #[test]
    fn protocol_mismatch_and_second_hello_abort() {
        let mut out = Vec::new();
        let mut connection = Connection::new(config());
        let progress = connection
            .on_message(
                ClientMessage::Hello {
                    protocol_version: PROTOCOL_VERSION + 1,
                    client_version: "x".into(),
                    capabilities: vec![],
                },
                &mut out,
            )
            .unwrap();
        assert_eq!(progress, Progress::Close);
        match &messages(&out)[0] {
            ServerMessage::Error { error } => {
                assert_eq!(error.code, ErrorCode::UnsupportedProtocol)
            }
            other => panic!("expected error, got {other:?}"),
        }

        let mut out = Vec::new();
        let mut connection = Connection::new(config());
        assert_eq!(
            connection.on_message(hello(), &mut out).unwrap(),
            Progress::Continue
        );
        assert_eq!(
            connection.on_message(hello(), &mut out).unwrap(),
            Progress::Close
        );
        let replies = messages(&out);
        assert!(
            matches!(&replies[1], ServerMessage::Error { error } if error.code == ErrorCode::AlreadyInitialized)
        );
    }

    #[test]
    fn unknown_method_and_missing_echo_payload_use_structured_errors() {
        let mut out = Vec::new();
        let mut connection = Connection::new(config());
        connection.on_message(hello(), &mut out).unwrap();
        connection
            .on_message(
                ClientMessage::Request {
                    id: 3,
                    method: "nope".into(),
                    params: json!({}),
                },
                &mut out,
            )
            .unwrap();
        connection
            .on_message(
                ClientMessage::Request {
                    id: 4,
                    method: "echo".into(),
                    params: json!({}),
                },
                &mut out,
            )
            .unwrap();
        let replies = messages(&out);
        match &replies[1] {
            ServerMessage::Response {
                id: 3,
                error: Some(error),
                ..
            } => {
                assert_eq!(error.code, ErrorCode::UnknownMethod);
            }
            other => panic!("expected error response, got {other:?}"),
        }
        match &replies[2] {
            ServerMessage::Response {
                id: 4,
                error: Some(error),
                ..
            } => {
                assert_eq!(error.code, ErrorCode::InvalidParams);
            }
            other => panic!("expected error response, got {other:?}"),
        }
    }

    #[test]
    fn heartbeat_pings_and_closes_when_pongs_stop() {
        let mut out = Vec::new();
        let mut connection = Connection::new(config());
        connection.on_message(hello(), &mut out).unwrap();
        let start = Instant::now();
        // First tick after the interval sends a ping.
        connection
            .on_tick(start + Duration::from_millis(100), &mut out)
            .unwrap();
        let replies = messages(&out);
        let ping_id = match replies.last().unwrap() {
            ServerMessage::Ping { id } => *id,
            other => panic!("expected ping, got {other:?}"),
        };
        // A wrong pong does not clear the outstanding ping.
        connection
            .on_message(ClientMessage::Pong { id: ping_id + 1 }, &mut out)
            .unwrap();
        assert_eq!(connection.awaiting_pong, Some(ping_id));
        // Correct pong clears it.
        connection
            .on_message(ClientMessage::Pong { id: ping_id }, &mut out)
            .unwrap();
        assert_eq!(connection.awaiting_pong, None);
        // Send another ping and let it time out.
        connection
            .on_tick(start + Duration::from_millis(300), &mut out)
            .unwrap();
        let progress = connection
            .on_tick(
                start + Duration::from_millis(300) + Duration::from_millis(300),
                &mut out,
            )
            .unwrap();
        assert_eq!(progress, Progress::Close);
        let replies = messages(&out);
        match replies.last().unwrap() {
            ServerMessage::Error { error } => assert_eq!(error.code, ErrorCode::HeartbeatTimeout),
            other => panic!("expected heartbeat timeout, got {other:?}"),
        }
    }

    fn event_titles(out: &[u8]) -> Vec<(String, u64)> {
        messages(out)
            .into_iter()
            .filter_map(|message| match message {
                ServerMessage::Event { topic, seq, .. } => Some((topic, seq)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn topic_filter_merges_and_matches() {
        let mut filter = TopicFilter::default();
        assert!(!filter.matches(cob_server_protocol::TOPIC_FILES_CHANGED));
        filter.merge(vec![cob_server_protocol::TOPIC_FILES_CHANGED.to_string()]);
        assert!(filter.matches(cob_server_protocol::TOPIC_FILES_CHANGED));
        assert!(!filter.matches(cob_server_protocol::TOPIC_GIT_CHANGED));
        filter.merge(vec![cob_server_protocol::TOPIC_GIT_CHANGED.to_string()]);
        assert!(filter.matches(cob_server_protocol::TOPIC_FILES_CHANGED));
        assert!(filter.matches(cob_server_protocol::TOPIC_GIT_CHANGED));
        filter.merge(Vec::new());
        assert!(filter.matches("anything"));

        // Unsubscribing one topic from the catch-all filter excludes it and
        // keeps other (including future) topics; re-subscribing restores it.
        let (removed, empty) =
            filter.remove(&[cob_server_protocol::TOPIC_FILES_CHANGED.to_string()]);
        assert_eq!(
            removed,
            vec![cob_server_protocol::TOPIC_FILES_CHANGED.to_string()]
        );
        assert!(!empty);
        assert!(!filter.matches(cob_server_protocol::TOPIC_FILES_CHANGED));
        assert!(filter.matches(cob_server_protocol::TOPIC_GIT_CHANGED));
        assert!(filter.matches(cob_server_protocol::TOPIC_EVENTS_LAGGED));
        filter.merge(vec![cob_server_protocol::TOPIC_FILES_CHANGED.to_string()]);
        assert!(filter.matches(cob_server_protocol::TOPIC_FILES_CHANGED));

        // In explicit mode removing the last topic empties the filter.
        let mut explicit = TopicFilter::default();
        explicit.merge(vec![cob_server_protocol::TOPIC_GIT_CHANGED.to_string()]);
        let (removed, empty) =
            explicit.remove(&[cob_server_protocol::TOPIC_FILES_CHANGED.to_string()]);
        assert!(removed.is_empty());
        assert!(!empty);
        let (removed, empty) =
            explicit.remove(&[cob_server_protocol::TOPIC_GIT_CHANGED.to_string()]);
        assert_eq!(
            removed,
            vec![cob_server_protocol::TOPIC_GIT_CHANGED.to_string()]
        );
        assert!(empty);
    }

    #[test]
    fn unsubscribe_topics_keeps_remaining_filter_and_releases_when_empty() {
        let dir = tempfile::tempdir().unwrap();
        let core = Arc::new(Core::new());
        let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
        let mut connection = Connection::with_core(config(), core);
        let mut out = Vec::new();
        connection.on_message(hello(), &mut out).unwrap();
        let subscribe = connection
            .handle_request(
                1,
                METHOD_EVENTS_SUBSCRIBE,
                &json!({
                    "workspace_id": info.id,
                    "topics": [
                        cob_server_protocol::TOPIC_FILES_CHANGED,
                        cob_server_protocol::TOPIC_GIT_CHANGED,
                    ],
                }),
            )
            .expect("subscribe response");
        assert!(matches!(
            subscribe,
            ServerMessage::Response { error: None, .. }
        ));

        let partial = connection
            .handle_request(
                2,
                METHOD_EVENTS_UNSUBSCRIBE,
                &json!({
                    "workspace_id": info.id,
                    "topics": [cob_server_protocol::TOPIC_FILES_CHANGED],
                }),
            )
            .expect("unsubscribe response");
        match partial {
            ServerMessage::Response {
                result: Some(value),
                error: None,
                ..
            } => {
                let result: UnsubscribeEventsResult = serde_json::from_value(value).unwrap();
                assert!(!result.unsubscribed);
                assert_eq!(
                    result.removed_topics,
                    vec![cob_server_protocol::TOPIC_FILES_CHANGED.to_string()]
                );
            }
            other => panic!("expected unsubscribe response, got {other:?}"),
        }
        assert!(connection.events_rx.is_some());
        let filter = connection.subscriptions.get(&info.id).unwrap();
        assert!(!filter.matches(cob_server_protocol::TOPIC_FILES_CHANGED));
        assert!(filter.matches(cob_server_protocol::TOPIC_GIT_CHANGED));

        let last = connection
            .handle_request(
                3,
                METHOD_EVENTS_UNSUBSCRIBE,
                &json!({
                    "workspace_id": info.id,
                    "topics": [cob_server_protocol::TOPIC_GIT_CHANGED],
                }),
            )
            .expect("unsubscribe response");
        match last {
            ServerMessage::Response {
                result: Some(value),
                error: None,
                ..
            } => {
                let result: UnsubscribeEventsResult = serde_json::from_value(value).unwrap();
                assert!(result.unsubscribed);
                assert_eq!(
                    result.removed_topics,
                    vec![cob_server_protocol::TOPIC_GIT_CHANGED.to_string()]
                );
            }
            other => panic!("expected unsubscribe response, got {other:?}"),
        }
        assert!(connection.subscriptions.is_empty());
        assert!(connection.events_rx.is_none());
    }

    #[test]
    fn lagged_notice_writes_event_for_subscribed_workspace() {
        let mut connection = Connection::new(config());
        let mut filter = TopicFilter::default();
        filter.merge(Vec::new());
        connection.subscriptions.insert("ws-1".into(), filter);
        let mut out = Vec::new();
        connection
            .write_drain(
                &mut out,
                EventDrain {
                    events: Vec::new(),
                    lagged: vec![
                        LaggedEvents {
                            workspace_id: "ws-1".into(),
                            dropped: 7,
                            seq: 42,
                        },
                        LaggedEvents {
                            workspace_id: "ws-other".into(),
                            dropped: 3,
                            seq: 9,
                        },
                    ],
                },
            )
            .unwrap();
        let replies = messages(&out);
        assert_eq!(replies.len(), 1);
        match &replies[0] {
            ServerMessage::Event {
                topic,
                seq,
                payload,
            } => {
                assert_eq!(topic, TOPIC_EVENTS_LAGGED);
                assert_eq!(*seq, 42);
                let payload: EventsLaggedPayload = serde_json::from_value(payload.clone()).unwrap();
                assert_eq!(
                    payload,
                    EventsLaggedPayload {
                        workspace_id: "ws-1".into(),
                        dropped: 7,
                        seq: 42,
                    }
                );
            }
            other => panic!("expected lagged event, got {other:?}"),
        }
    }

    #[test]
    fn subscriptions_filter_topics_and_broadcast_to_multiple_connections() {
        let dir = tempfile::tempdir().unwrap();
        let core = Arc::new(Core::new());
        let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
        let mut config = config();
        config.heartbeat_interval = Duration::from_secs(60);
        let mut files_only = Connection::with_core(config.clone(), core.clone());
        let mut all_topics = Connection::with_core(config, core);
        let mut files_out = Vec::new();
        let mut all_out = Vec::new();
        files_only.on_message(hello(), &mut files_out).unwrap();
        all_topics.on_message(hello(), &mut all_out).unwrap();

        let subscribe_files = files_only
            .handle_request(
                1,
                METHOD_EVENTS_SUBSCRIBE,
                &json!({
                    "workspace_id": info.id,
                    "topics": [cob_server_protocol::TOPIC_FILES_CHANGED],
                }),
            )
            .expect("subscribe response");
        assert!(matches!(
            subscribe_files,
            ServerMessage::Response { error: None, .. }
        ));
        let subscribe_all = all_topics
            .handle_request(
                1,
                METHOD_EVENTS_SUBSCRIBE,
                &json!({ "workspace_id": info.id }),
            )
            .expect("subscribe response");
        assert!(matches!(
            subscribe_all,
            ServerMessage::Response { error: None, .. }
        ));

        std::fs::write(dir.path().join("event.txt"), "x").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            files_only.poll_events(&mut files_out).unwrap();
            all_topics.poll_events(&mut all_out).unwrap();
            let file_events = event_titles(&files_out);
            let all_events = event_titles(&all_out);
            let all_seen = all_events
                .iter()
                .any(|(topic, _)| topic == cob_server_protocol::TOPIC_FILES_CHANGED)
                && all_events
                    .iter()
                    .any(|(topic, _)| topic == cob_server_protocol::TOPIC_GIT_CHANGED);
            if !file_events.is_empty() && all_seen {
                break;
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for events: files={file_events:?} all={all_events:?}");
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        let file_events = event_titles(&files_out);
        assert!(
            file_events
                .iter()
                .all(|(topic, _)| topic == cob_server_protocol::TOPIC_FILES_CHANGED)
        );
        let all_topic_names: HashSet<String> = event_titles(&all_out)
            .into_iter()
            .map(|(topic, _)| topic)
            .collect();
        assert!(all_topic_names.contains(cob_server_protocol::TOPIC_FILES_CHANGED));
        assert!(all_topic_names.contains(cob_server_protocol::TOPIC_GIT_CHANGED));

        // Unsubscribing removes the workspace and drops the event stream once
        // the connection has no subscriptions left.
        let unsubscribe = files_only
            .handle_request(
                2,
                METHOD_EVENTS_UNSUBSCRIBE,
                &json!({ "workspace_id": info.id }),
            )
            .expect("unsubscribe response");
        match unsubscribe {
            ServerMessage::Response {
                result: Some(value),
                error: None,
                ..
            } => {
                let result: UnsubscribeEventsResult = serde_json::from_value(value).unwrap();
                assert!(result.unsubscribed);
            }
            other => panic!("expected unsubscribe response, got {other:?}"),
        }
        assert!(files_only.subscriptions.is_empty());
        assert!(files_only.events_rx.is_none());
        assert!(all_topics.events_rx.is_some());

        let repeat = files_only
            .handle_request(
                3,
                METHOD_EVENTS_UNSUBSCRIBE,
                &json!({ "workspace_id": info.id }),
            )
            .expect("unsubscribe response");
        match repeat {
            ServerMessage::Response {
                result: Some(value),
                error: None,
                ..
            } => {
                let result: UnsubscribeEventsResult = serde_json::from_value(value).unwrap();
                assert!(!result.unsubscribed);
            }
            other => panic!("expected unsubscribe response, got {other:?}"),
        }
    }

    fn config_with_heartbeat(heartbeat: Duration) -> ServerConfig {
        ServerConfig {
            heartbeat_interval: heartbeat,
            ..config()
        }
    }

    fn write_search_fixture(root: &std::path::Path, buckets: usize, files_per_bucket: usize) {
        for bucket in 0..buckets {
            let dir = root.join(format!("bucket{bucket:03}"));
            std::fs::create_dir_all(&dir).unwrap();
            for file in 0..files_per_bucket {
                std::fs::write(
                    dir.join(format!("file{file:03}.txt")),
                    "alpha beta gamma delta epsilon\n",
                )
                .unwrap();
            }
        }
        std::fs::write(root.join("target.txt"), "needle marker\n").unwrap();
    }

    /// Poll `on_tick` until every pending background job wrote its response.
    /// Bounded so a stalled worker fails the test instead of hanging.
    fn wait_for_jobs<W: Write>(connection: &mut Connection, out: &mut W) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !connection.pending.is_empty() {
            connection.on_tick(Instant::now(), out).unwrap();
            if Instant::now() >= deadline {
                panic!(
                    "timed out waiting for {} background job(s)",
                    connection.pending.len()
                );
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn response_index(replies: &[ServerMessage], id: u64) -> Option<usize> {
        replies.iter().position(|message| {
            matches!(
                message,
                ServerMessage::Response { id: response_id, .. } if *response_id == id
            )
        })
    }

    fn assert_registry_empty(registry: &CancelRegistry) {
        let state = registry.inner.lock().unwrap();
        assert!(state.active.is_empty(), "active cancels remain");
        assert!(state.early.is_empty(), "early cancels remain");
    }

    #[test]
    fn files_search_and_find_use_shared_cancel_registry() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hit.txt"), "needle\n").unwrap();
        let core = Arc::new(Core::new());
        let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
        let registry = CancelRegistry::new();
        let mut connection =
            Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core);
        connection.set_cancel_registry(registry.clone());
        let mut out = Vec::new();
        connection.on_message(hello(), &mut out).unwrap();

        // A cancel recorded before the request registers stops the walk.
        registry.cancel(7);
        connection
            .on_message(
                ClientMessage::Request {
                    id: 7,
                    method: METHOD_FILES_SEARCH.into(),
                    params: json!({"workspace_id": info.id, "query": "needle"}),
                },
                &mut out,
            )
            .unwrap();
        // Cancelling an unknown id does not disturb the connection, and the
        // early entry is discarded once the transport delivers the Cancel.
        registry.cancel(404);
        connection
            .on_message(ClientMessage::Cancel { id: 404 }, &mut out)
            .unwrap();
        connection
            .on_message(
                ClientMessage::Request {
                    id: 8,
                    method: "health".into(),
                    params: json!({}),
                },
                &mut out,
            )
            .unwrap();
        connection
            .on_message(
                ClientMessage::Request {
                    id: 9,
                    method: METHOD_FILES_FIND.into(),
                    params: json!({"workspace_id": info.id, "query": "hit"}),
                },
                &mut out,
            )
            .unwrap();
        wait_for_jobs(&mut connection, &mut out);
        let replies = messages(&out);
        let search_index = response_index(&replies, 7).expect("search response");
        match &replies[search_index] {
            ServerMessage::Response {
                id: 7,
                result: None,
                error: Some(error),
            } => assert_eq!(error.code, ErrorCode::Cancelled),
            other => panic!("expected cancelled error, got {other:?}"),
        }
        let health_index = response_index(&replies, 8).expect("health response");
        assert!(matches!(
            &replies[health_index],
            ServerMessage::Response {
                id: 8,
                error: None,
                ..
            }
        ));
        let find_index = response_index(&replies, 9).expect("find response");
        match &replies[find_index] {
            ServerMessage::Response {
                id: 9,
                result: Some(value),
                error: None,
            } => {
                let result: cob_server_protocol::FilesFindResult =
                    serde_json::from_value(value.clone()).unwrap();
                assert!(result.hits.iter().any(|hit| hit.path == "hit.txt"));
            }
            other => panic!("expected find response, got {other:?}"),
        }
        assert_eq!(
            replies
                .iter()
                .filter(|message| matches!(message, ServerMessage::Response { .. }))
                .count(),
            3
        );
        assert_registry_empty(&registry);
    }

    #[test]
    fn core_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Core>();
    }

    #[test]
    fn search_runs_in_background_while_health_and_ping_are_answered() {
        let dir = tempfile::tempdir().unwrap();
        write_search_fixture(dir.path(), 60, 50);
        let core = Arc::new(Core::new());
        let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
        let registry = CancelRegistry::new();
        let mut connection =
            Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core);
        connection.set_cancel_registry(registry.clone());
        let mut out = Vec::new();
        connection.on_message(hello(), &mut out).unwrap();

        // Start a long search over an absent token: it is handed to a worker
        // and the connection loop returns without waiting for it.
        connection
            .on_message(
                ClientMessage::Request {
                    id: 20,
                    method: METHOD_FILES_SEARCH.into(),
                    params: json!({
                        "workspace_id": info.id,
                        "query": "zzz_absent_token",
                    }),
                },
                &mut out,
            )
            .unwrap();
        assert_eq!(connection.pending.len(), 1);
        assert!(response_index(&messages(&out), 20).is_none());

        // While the search is pending, ping and health are answered right away.
        connection
            .on_message(ClientMessage::Ping { id: 55 }, &mut out)
            .unwrap();
        connection
            .on_message(
                ClientMessage::Request {
                    id: 21,
                    method: "health".into(),
                    params: json!({}),
                },
                &mut out,
            )
            .unwrap();
        let replies = messages(&out);
        assert!(
            replies
                .iter()
                .any(|message| matches!(message, ServerMessage::Pong { id: 55 }))
        );
        let health_index = response_index(&replies, 21).expect("health response");
        if let Some(search_index) = response_index(&replies, 20) {
            assert!(
                health_index < search_index,
                "health must be written before the search response"
            );
        }

        wait_for_jobs(&mut connection, &mut out);
        let replies = messages(&out);
        let health_index = response_index(&replies, 21).expect("health response");
        let search_index = response_index(&replies, 20).expect("search response");
        assert!(health_index < search_index);
        match &replies[search_index] {
            ServerMessage::Response {
                id: 20,
                result: Some(value),
                error: None,
            } => {
                let result: cob_server_protocol::FilesSearchResult =
                    serde_json::from_value(value.clone()).unwrap();
                assert!(result.hits.is_empty());
                assert!(result.files_scanned > 0);
            }
            other => panic!("expected search response, got {other:?}"),
        }
        assert_registry_empty(&registry);

        // A pending search cancelled from another thread reports cancelled
        // and clears its registry entry.
        connection
            .on_message(
                ClientMessage::Request {
                    id: 22,
                    method: METHOD_FILES_SEARCH.into(),
                    params: json!({
                        "workspace_id": info.id,
                        "query": "zzz_absent_token",
                    }),
                },
                &mut out,
            )
            .unwrap();
        registry.cancel(22);
        wait_for_jobs(&mut connection, &mut out);
        let replies = messages(&out);
        let cancel_index = response_index(&replies, 22).expect("cancelled response");
        match &replies[cancel_index] {
            ServerMessage::Response {
                id: 22,
                result: None,
                error: Some(error),
            } => assert_eq!(error.code, ErrorCode::Cancelled),
            other => panic!("expected cancelled error, got {other:?}"),
        }
        assert_registry_empty(&registry);
    }

    #[test]
    fn concurrent_searches_write_responses_with_their_own_ids() {
        let dir = tempfile::tempdir().unwrap();
        write_search_fixture(dir.path(), 30, 30);
        let core = Arc::new(Core::new());
        let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
        let registry = CancelRegistry::new();
        let mut connection =
            Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core);
        connection.set_cancel_registry(registry.clone());
        let mut out = Vec::new();
        connection.on_message(hello(), &mut out).unwrap();

        let requests = [
            (
                30,
                METHOD_FILES_SEARCH,
                json!({"workspace_id": info.id, "query": "needle marker"}),
            ),
            (
                31,
                METHOD_FILES_FIND,
                json!({"workspace_id": info.id, "query": "target"}),
            ),
            (
                32,
                METHOD_FILES_SEARCH,
                json!({"workspace_id": info.id, "query": "zzz_absent_token"}),
            ),
        ];
        for (id, method, params) in &requests {
            connection
                .on_message(
                    ClientMessage::Request {
                        id: *id,
                        method: (*method).into(),
                        params: params.clone(),
                    },
                    &mut out,
                )
                .unwrap();
        }
        wait_for_jobs(&mut connection, &mut out);
        let replies = messages(&out);
        for (id, method, _) in &requests {
            let index = response_index(&replies, *id).expect("search response");
            match (*method, &replies[index]) {
                (
                    METHOD_FILES_SEARCH,
                    ServerMessage::Response {
                        result: Some(value),
                        error: None,
                        ..
                    },
                ) => {
                    let result: cob_server_protocol::FilesSearchResult =
                        serde_json::from_value(value.clone()).unwrap();
                    if *id == 30 {
                        assert!(result.hits.iter().any(|hit| hit.path == "target.txt"));
                    } else {
                        assert!(result.hits.is_empty());
                    }
                }
                (
                    METHOD_FILES_FIND,
                    ServerMessage::Response {
                        result: Some(value),
                        error: None,
                        ..
                    },
                ) => {
                    let result: cob_server_protocol::FilesFindResult =
                        serde_json::from_value(value.clone()).unwrap();
                    assert!(result.hits.iter().any(|hit| hit.path == "target.txt"));
                }
                other => panic!("unexpected response for id {id}: {other:?}"),
            }
        }
        assert_registry_empty(&registry);
    }

    #[test]
    fn late_worker_preserves_reused_request_id() {
        let registry = CancelRegistry::new();
        let old = registry.register(41);
        registry.cancel(41);
        registry.finish(41);
        let current = registry.register(41);
        registry.finish_worker(41, &old);
        registry.cancel(41);
        assert!(current.is_cancelled());
        registry.finish_worker(41, &current);
        assert_registry_empty(&registry);
    }

    #[test]
    fn pending_git_cancel_writes_once_and_ignores_late_results() {
        // Controlled channels make both late-result orderings deterministic.
        for kind in [JobKind::GitQuery, JobKind::AgentDiscovery] {
            for send_before_cancel in [false, true] {
                let registry = CancelRegistry::new();
                let token = registry.register(41);
                let (tx, rx) = mpsc::channel();
                let mut jobs = PendingJobs::default();
                jobs.push(PendingJob {
                    id: 41,
                    kind,
                    receiver: rx,
                });
                let mut out = Vec::new();
                if send_before_cancel {
                    tx.send(Ok(json!({"stale": true}))).unwrap();
                }
                registry.cancel(41);
                assert!(token.is_cancelled());
                assert!(jobs.cancel(41, &registry, &mut out).unwrap());
                assert!(jobs.is_empty());
                assert_registry_empty(&registry);

                let replies = messages(&out);
                assert_eq!(replies.len(), 1);
                match &replies[0] {
                    ServerMessage::Response {
                        id: 41,
                        result: None,
                        error: Some(error),
                    } => assert_eq!(error.code, ErrorCode::Cancelled),
                    other => panic!("expected cancelled response, got {other:?}"),
                }

                // A result sent after the cancelled response has nowhere to go.
                if !send_before_cancel {
                    assert!(tx.send(Ok(json!({"late": true}))).is_err());
                }
                jobs.drain_ready(&mut out).unwrap();
                assert_eq!(messages(&out).len(), 1);
                assert!(jobs.is_empty());
                assert_registry_empty(&registry);

                // A pending search is left to its cooperatively cancelled
                // worker; unknown ids are a no-op.
                let _search_token = registry.register(42);
                let (_search_tx, search_rx) = mpsc::channel();
                jobs.push(PendingJob {
                    id: 42,
                    kind: JobKind::Search,
                    receiver: search_rx,
                });
                assert!(!jobs.cancel(42, &registry, &mut out).unwrap());
                assert_eq!(jobs.len(), 1);
                assert!(!jobs.cancel(999, &registry, &mut out).unwrap());
                assert_eq!(messages(&out).len(), 1);
                registry.finish(42);
                assert_registry_empty(&registry);
            }
        }
    }

    #[test]
    fn connection_cancels_pending_git_query_while_health_and_ping_are_answered() {
        let registry = CancelRegistry::new();
        let mut connection = Connection::new(config_with_heartbeat(Duration::from_secs(60)));
        connection.set_cancel_registry(registry.clone());
        let mut out = Vec::new();
        connection.on_message(hello(), &mut out).unwrap();

        // Install a pending Git query backed by a test-controlled channel, in
        // the same shape `spawn_git_query` produces.
        let token = connection.cancel_registry.register(70);
        let (tx, rx) = mpsc::channel();
        connection.pending.push(PendingJob {
            id: 70,
            kind: JobKind::GitQuery,
            receiver: rx,
        });
        let now = Instant::now();
        assert!(
            connection.next_tick_in(now) <= PENDING_POLL_INTERVAL,
            "pending jobs must cap the wait at 10ms"
        );

        // Health and ping are answered while the Git query stays pending.
        connection
            .on_message(ClientMessage::Ping { id: 55 }, &mut out)
            .unwrap();
        connection
            .on_message(
                ClientMessage::Request {
                    id: 71,
                    method: "health".into(),
                    params: json!({}),
                },
                &mut out,
            )
            .unwrap();
        let replies = messages(&out);
        assert!(
            replies
                .iter()
                .any(|message| matches!(message, ServerMessage::Pong { id: 55 }))
        );
        let health = response_index(&replies, 71).expect("health response");
        assert!(matches!(
            &replies[health],
            ServerMessage::Response {
                id: 71,
                error: None,
                ..
            }
        ));
        assert!(response_index(&replies, 70).is_none());
        assert_eq!(connection.pending.len(), 1);

        // The reader thread flips the token when it decodes Cancel; the loop
        // must answer Cancelled immediately and drop the job.
        registry.cancel(70);
        assert!(token.is_cancelled());
        connection
            .on_message(ClientMessage::Cancel { id: 70 }, &mut out)
            .unwrap();
        let replies = messages(&out);
        let cancelled = response_index(&replies, 70).expect("cancelled response");
        match &replies[cancelled] {
            ServerMessage::Response {
                id: 70,
                result: None,
                error: Some(error),
            } => assert_eq!(error.code, ErrorCode::Cancelled),
            other => panic!("expected cancelled error, got {other:?}"),
        }
        assert!(connection.pending.is_empty());
        assert_registry_empty(&registry);
        assert!(connection.next_tick_in(Instant::now()) > PENDING_POLL_INTERVAL);

        // The worker finishes the query afterwards; its result is dropped and
        // no second response is ever written.
        assert!(tx.send(Ok(json!({"late": true}))).is_err());
        connection.on_tick(Instant::now(), &mut out).unwrap();
        assert_eq!(
            messages(&out)
                .iter()
                .filter(|message| matches!(message, ServerMessage::Response { id: 70, .. }))
                .count(),
            1
        );
        assert_eq!(messages(&out).len(), replies.len());

        // Cancelling an unknown or already completed synchronous id stays a
        // no-op and cleans up any early entry.
        registry.cancel(999);
        connection
            .on_message(ClientMessage::Cancel { id: 999 }, &mut out)
            .unwrap();
        registry.cancel(71);
        connection
            .on_message(ClientMessage::Cancel { id: 71 }, &mut out)
            .unwrap();
        assert_eq!(messages(&out).len(), replies.len());
        assert_registry_empty(&registry);
    }

    #[test]
    fn precancelled_git_query_returns_cancelled_without_running() {
        let core = Arc::new(Core::new());
        let registry = CancelRegistry::new();
        let mut connection =
            Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core);
        connection.set_cancel_registry(registry.clone());
        let mut out = Vec::new();
        connection.on_message(hello(), &mut out).unwrap();

        // No workspace is open: running the query would fail with NotFound.
        // Remembering the cancel before the request must short-circuit it.
        registry.cancel(11);
        connection
            .on_message(
                ClientMessage::Request {
                    id: 11,
                    method: METHOD_GIT_STATUS.into(),
                    params: json!({"workspace_id": "missing-workspace"}),
                },
                &mut out,
            )
            .unwrap();
        wait_for_jobs(&mut connection, &mut out);
        let replies = messages(&out);
        let index = response_index(&replies, 11).expect("git status response");
        match &replies[index] {
            ServerMessage::Response {
                id: 11,
                result: None,
                error: Some(error),
            } => assert_eq!(error.code, ErrorCode::Cancelled),
            other => panic!("expected cancelled error, got {other:?}"),
        }
        assert_eq!(
            replies
                .iter()
                .filter(|message| matches!(message, ServerMessage::Response { .. }))
                .count(),
            1
        );
        assert_registry_empty(&registry);
    }

    fn run_git(root: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn keyed_push_survives_disconnect_and_matches_remote() {
        use cob_server_protocol::{METHOD_GIT_PUSH, METHOD_GIT_PUSH_STATUS};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        run_git(root, &["init", "-b", "main"]);
        run_git(
            root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "--allow-empty",
                "-m",
                "first",
            ],
        );
        run_git(root, &["init", "--bare", "remote.git"]);
        run_git(root, &["remote", "add", "origin", "remote.git"]);
        run_git(root, &["config", "core.hooksPath", ".git/hooks"]);
        let hook = root.join(".git/hooks/pre-push");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(
            &hook,
            r#"#!/bin/sh
if test ! -f retry; then
    test "$GIT_TERMINAL_PROMPT" = 0 || exit 1
    export GIT_ASKPASS='sh .git/test-askpass'
    printf 'protocol=https\nhost=example.invalid\nusername=test\n\n' |
        git -c credential.helper= credential fill | grep -q '^password=fixture-secret$' || exit 1
    echo 'fatal: Authentication failed for https://test:fixture-secret@example.invalid' >&2
    exit 1
fi
touch entered
i=0
while test ! -f release; do
    i=$((i+1))
    test $i -lt 150 || exit 1
    sleep .1
done
"#,
        )
        .unwrap();
        std::fs::write(root.join(".git/test-askpass"), "echo fixture-secret\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let core = Arc::new(Core::new());
        let info = core.open_workspace(&root.to_string_lossy()).unwrap();
        let connect = || {
            let mut c =
                Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core.clone());
            c.on_message(hello(), &mut Vec::new()).unwrap();
            c
        };
        let params = json!({"workspace_id":info.id,"idempotency_key":"disconnect"});
        let denied = core.call(METHOD_GIT_PUSH, &params).unwrap_err();
        assert_eq!(denied.code, ErrorCode::PermissionDenied);
        let status = core.call(METHOD_GIT_PUSH_STATUS, &params).unwrap();
        assert_eq!(status["phase"], "failed");
        assert!(!format!("{denied:?} {status}").contains("fixture-secret"));
        std::fs::write(root.join("retry"), "").unwrap();
        let mut first = connect();
        assert!(first.handle_request(1, METHOD_GIT_PUSH, &params).is_none());
        let deadline = Instant::now() + Duration::from_secs(20);
        while !root.join("entered").exists() {
            assert!(
                Instant::now() < deadline,
                "{:?}",
                core.call(METHOD_GIT_PUSH_STATUS, &params)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(first);
        let mut second = connect();
        assert_eq!(
            request_ok(&mut second, 2, METHOD_GIT_PUSH_STATUS, params.clone())["phase"],
            "connecting"
        );
        std::fs::write(root.join("release"), "").unwrap();
        loop {
            let status = request_ok(&mut second, 3, METHOD_GIT_PUSH_STATUS, params.clone());
            assert!(status["error"].is_null(), "{status}");
            if status["phase"] == "succeeded" {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        let rev = |path: &std::path::Path, reference: &str| {
            std::process::Command::new("git")
                .current_dir(path)
                .args(["rev-parse", reference])
                .output()
                .unwrap()
                .stdout
        };
        let head = rev(root, "HEAD");
        assert!(!head.is_empty());
        assert_eq!(head, rev(&root.join("remote.git"), "refs/heads/main"));
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        assert_eq!(core.call(METHOD_GIT_PUSH, &params).unwrap()["ok"], true);
    }

    #[test]
    fn shared_git_fifo_bounds_cancels_and_drops_disconnected_writes() {
        let dir = tempfile::tempdir().unwrap();
        run_git(dir.path(), &["init"]);
        for name in ["cancelled", "disconnected", "kept"] {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        let core = Arc::new(Core::new());
        let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
        let connect = || {
            let mut c =
                Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core.clone());
            c.on_message(hello(), &mut Vec::new()).unwrap();
            c
        };
        let mut first = connect();
        let mut second = connect();
        let stage = |id, name: &str| ClientMessage::Request {
            id,
            method: cob_server_protocol::METHOD_GIT_STAGE.into(),
            params: json!({"workspace_id":info.id, "paths":[name], "all":false}),
        };
        // Pause the single worker at completion of a failed operation.
        let (entered, ready) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        core.enqueue_git_write(
            cob_server_protocol::METHOD_GIT_STAGE,
            &Value::Null,
            Arc::default(),
            move |result| {
                entered.send(result.is_err()).unwrap();
                let _ = gate.recv_timeout(Duration::from_secs(15));
            },
        )
        .unwrap();
        assert!(ready.recv_timeout(Duration::from_secs(5)).unwrap());
        let mut out = Vec::new();
        first.on_message(stage(1, "cancelled"), &mut out).unwrap();
        for id in 2..=32 {
            second
                .on_message(stage(id, "disconnected"), &mut out)
                .unwrap();
        }
        assert!(out.is_empty());
        first.on_message(stage(33, "kept"), &mut out).unwrap();
        first
            .on_message(ClientMessage::Cancel { id: 1 }, &mut out)
            .unwrap();
        first.on_message(stage(34, "kept"), &mut out).unwrap();
        assert_eq!(first.pending.len(), 1);
        drop(second);
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !first.pending.is_empty() {
            assert!(Instant::now() < deadline);
            first.on_tick(Instant::now(), &mut out).unwrap();
            std::thread::yield_now();
        }
        let replies = messages(&out);
        assert!(
            matches!(
                replies.as_slice(),
                [
                    ServerMessage::Response {
                        id: 33,
                        error: Some(ProtocolError {
                            code: ErrorCode::Conflict,
                            ..
                        }),
                        ..
                    },
                    ServerMessage::Response {
                        id: 1,
                        error: Some(ProtocolError {
                            code: ErrorCode::Cancelled,
                            ..
                        }),
                        ..
                    },
                    ServerMessage::Response {
                        id: 34,
                        error: None,
                        ..
                    }
                ]
            ),
            "{replies:?}"
        );
        let index = std::process::Command::new("git")
            .current_dir(dir.path())
            .arg("ls-files")
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(index.stdout).unwrap().trim(), "kept");
    }

    #[test]
    fn git_status_and_log_run_in_background_and_serve_health() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        run_git(root, &["init"]);
        run_git(root, &["config", "user.email", "test@example.com"]);
        run_git(root, &["config", "user.name", "Test"]);
        run_git(root, &["config", "core.autocrlf", "false"]);
        std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
        run_git(root, &["add", "tracked.txt"]);
        run_git(root, &["commit", "-m", "initial"]);
        std::fs::write(root.join("tracked.txt"), "one\ntwo\n").unwrap();
        std::fs::write(root.join("untracked.txt"), "new\n").unwrap();

        let core = Arc::new(Core::new());
        let info = core.open_workspace(&root.to_string_lossy()).unwrap();
        let registry = CancelRegistry::new();
        let mut connection =
            Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core);
        connection.set_cancel_registry(registry.clone());
        let mut out = Vec::new();
        connection.on_message(hello(), &mut out).unwrap();

        connection
            .on_message(
                ClientMessage::Request {
                    id: 50,
                    method: METHOD_GIT_STATUS.into(),
                    params: json!({"workspace_id": info.id}),
                },
                &mut out,
            )
            .unwrap();
        connection
            .on_message(
                ClientMessage::Request {
                    id: 51,
                    method: METHOD_GIT_LOG.into(),
                    params: json!({"workspace_id": info.id, "limit": 5}),
                },
                &mut out,
            )
            .unwrap();
        // While Git runs off-thread, ping and health are answered immediately.
        connection
            .on_message(ClientMessage::Ping { id: 56 }, &mut out)
            .unwrap();
        connection
            .on_message(
                ClientMessage::Request {
                    id: 52,
                    method: "health".into(),
                    params: json!({}),
                },
                &mut out,
            )
            .unwrap();
        wait_for_jobs(&mut connection, &mut out);
        let replies = messages(&out);
        assert!(
            replies
                .iter()
                .any(|message| matches!(message, ServerMessage::Pong { id: 56 }))
        );
        assert!(matches!(
            &replies[response_index(&replies, 52).expect("health response")],
            ServerMessage::Response {
                id: 52,
                error: None,
                ..
            }
        ));
        let status_index = response_index(&replies, 50).expect("git status response");
        match &replies[status_index] {
            ServerMessage::Response {
                result: Some(value),
                error: None,
                ..
            } => {
                let status: cob_server_protocol::GitStatusResult =
                    serde_json::from_value(value.clone()).unwrap();
                assert!(status.is_repo);
                assert!(
                    status
                        .files
                        .iter()
                        .any(|file| file.path == "tracked.txt" && file.worktree == 'M')
                );
                assert!(
                    status
                        .files
                        .iter()
                        .any(|file| file.path == "untracked.txt" && file.kind == "untracked")
                );
            }
            other => panic!("expected git status response, got {other:?}"),
        }
        let log_index = response_index(&replies, 51).expect("git log response");
        match &replies[log_index] {
            ServerMessage::Response {
                result: Some(value),
                error: None,
                ..
            } => {
                let log: cob_server_protocol::GitLogResult =
                    serde_json::from_value(value.clone()).unwrap();
                assert_eq!(log.commits.len(), 1);
                assert_eq!(log.commits[0].subject, "initial");
            }
            other => panic!("expected git log response, got {other:?}"),
        }
        assert_eq!(
            replies
                .iter()
                .filter(|message| matches!(message, ServerMessage::Response { .. }))
                .count(),
            3
        );
        assert_registry_empty(&registry);
    }

    #[test]
    fn cancel_registry_flips_an_active_token_once() {
        let registry = CancelRegistry::new();
        let token = registry.register(5);
        registry.cancel(5);
        assert!(token.signal().lock().unwrap().0);
        // A second cancel for the same id is a no-op while it stays active.
        registry.cancel(5);
        registry.finish(5);
        assert!(registry.inner.lock().unwrap().active.is_empty());
    }

    #[test]
    fn malformed_frame_reports_error_and_keeps_connection() {
        let mut input = Vec::new();
        write_message(&mut input, &hello()).unwrap();
        input.extend_from_slice(b"not-json\n");
        write_message(
            &mut input,
            &ClientMessage::Request {
                id: 1,
                method: "health".into(),
                params: json!({}),
            },
        )
        .unwrap();
        let mut output = Vec::new();
        run_blocking(&mut Cursor::new(input), &mut output, config()).unwrap();
        let replies = messages(&output);
        assert!(
            matches!(&replies[1], ServerMessage::Error { error } if error.code == ErrorCode::MalformedFrame)
        );
        assert!(matches!(&replies[2], ServerMessage::Response { id: 1, .. }));
    }

    use cob_server_protocol::{
        AgentChangedEnvelope, AgentDiscoveryResult, AgentHealthDto, AgentListResult,
        AgentRespondResult, AgentSnapshot, HostDirResult, HostInfoResult, HostListDirsResult,
        METHOD_HOST_CANONICAL_DIR, METHOD_HOST_INFO, METHOD_HOST_LIST_DIRS, SessionAttachMode,
        SessionAttachResult, SessionCreateParams, SessionCreateResult, SessionEventDto, SessionEventEnvelope,
        SessionInput, SessionListResult, TOPIC_SESSION_EVENT, TOPIC_TERMINAL_DELTA,
        TerminalDeltaEnvelope, TerminalFrame, TerminalFrameDelta, TerminalSnapshotEnvelope,
        TerminalSnapshotResult,
    };

    fn session_config() -> ServerConfig {
        ServerConfig::new().with_heartbeat_interval(Duration::from_secs(60))
    }

    /// Closes every session owned by `core` when the test ends, even on panic.
    struct SessionCleanup {
        core: Arc<Core>,
    }

    impl SessionCleanup {
        fn new(core: &Arc<Core>) -> Self {
            Self {
                core: Arc::clone(core),
            }
        }
    }

    impl Drop for SessionCleanup {
        fn drop(&mut self) {
            for handle in self.core.sessions().list() {
                let _ = self.core.sessions().close(handle.id());
            }
        }
    }

    fn request_ok(
        connection: &mut Connection,
        id: u64,
        method: &str,
        params: serde_json::Value,
    ) -> serde_json::Value {
        match connection.handle_request(id, method, &params) {
            Some(ServerMessage::Response {
                id: response_id,
                result: Some(result),
                error: None,
            }) => {
                assert_eq!(response_id, id);
                result
            }
            other => panic!("expected ok response for {method}, got {other:?}"),
        }
    }

    fn request_err(
        connection: &mut Connection,
        id: u64,
        method: &str,
        params: serde_json::Value,
    ) -> ProtocolError {
        match connection.handle_request(id, method, &params) {
            Some(ServerMessage::Response {
                id: response_id,
                result: None,
                error: Some(error),
            }) => {
                assert_eq!(response_id, id);
                error
            }
            other => panic!("expected error response for {method}, got {other:?}"),
        }
    }

    fn frame_text(frame: &TerminalFrame) -> String {
        frame.cells.iter().map(|cell| cell.ch).collect()
    }

    fn drain_events(connection: &mut Connection, out: &mut Vec<u8>) -> Vec<ServerMessage> {
        let before = out.len();
        connection.poll_events(out).unwrap();
        messages(&out[before..])
    }

    fn wait_for_event(
        connection: &mut Connection,
        timeout: Duration,
        mut matches: impl FnMut(&ServerMessage) -> bool,
    ) -> ServerMessage {
        let deadline = Instant::now() + timeout;
        let mut out = Vec::new();
        loop {
            for message in drain_events(connection, &mut out) {
                if matches(&message) {
                    return message;
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for event");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn default_config_advertises_session_capabilities() {
        let capabilities = ServerConfig::new().capabilities;
        assert!(capabilities.contains(&CAPABILITY_SESSION.to_string()));
        assert!(capabilities.contains(&CAPABILITY_TERMINAL.to_string()));
    }

    #[test]
    fn ssh_and_stdio_reject_local_control_context_before_spawn() {
        let mut connection = Connection::new(ServerConfig::new());
        let error = request_err(
            &mut connection,
            1,
            METHOD_SESSION_CREATE,
            serde_json::json!({
                "cols": 80, "rows": 24,
                "control": {"endpoint":"127.0.0.1:12345","token":"pane-secret","pane_id":"p","exe":std::env::current_exe().unwrap()}
            }),
        );
        assert_eq!(error.code, ErrorCode::InvalidParams);
        assert!(connection.core.sessions().is_empty());
        assert!(!error.message.contains("pane-secret"));
    }

    #[test]
    fn shared_tree_conflicts_detach_reap_and_restore() {
        use cob_server_protocol::*;
        use serde_json::json;
        let state = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let store = || {
            Core::new()
                .with_session_store(state.path().to_owned())
                .unwrap()
        };
        let core = Arc::new(store());
        let _cleanup = SessionCleanup::new(&core);
        let mut a = Connection::with_core(session_config(), core.clone());
        let mut b = Connection::with_core(session_config(), core.clone());
        let attach = json!({"session_id":"default"});
        assert_eq!(
            request_err(
                &mut b,
                1,
                METHOD_TREE_ATTACH,
                json!({"session_id":"unknown"})
            )
            .code,
            ErrorCode::NotFound
        );
        let first = request_ok(&mut b, 2, METHOD_TREE_ATTACH, attach.clone());
        assert_eq!(first["idle_days"], 7);
        let open = json!({"root":root.path()});
        let id = request_ok(&mut a, 1, METHOD_WORKSPACE_OPEN, open.clone())["id"].clone();
        let created = request_ok(
            &mut a,
            2,
            METHOD_SESSION_CREATE,
            json!({"cols":80,"rows":24}),
        );
        let terminal = created["session"]["session_id"].as_str().unwrap();
        let layout = json!({
            "layout":{"tabs":[{"id":"tab","title":"split","active_pane":"e",
                "root":{"type":"split","split_id":"s","direction":"row","ratio":0.4,
                    "first":{"type":"leaf","pane_id":"t"},"second":{"type":"leaf","pane_id":"e"}}},
                {"id":"diff","title":"diff","root":{"type":"leaf","pane_id":"d"}}],"active_tab":"tab"},
            "panes":{"t":PaneRecord::terminal("shell","/").with_server_session(terminal,"term"),
                "e":PaneRecord::editor("editor","a.txt"),"d":PaneRecord::commit("diff","HEAD")}
        });
        let update = json!({"workspace_id":id,"expected_revision":0,"layout":layout});
        let mut invalid = update.clone();
        invalid["layout"]["panes"]
            .as_object_mut()
            .unwrap()
            .remove("t");
        assert_eq!(
            request_err(&mut a, 3, METHOD_TREE_UPDATE, invalid).code,
            ErrorCode::InvalidParams
        );
        assert_eq!(request_ok(&mut a, 4, METHOD_TREE_UPDATE, update.clone()), 1);
        assert_eq!(
            request_err(&mut b, 3, METHOD_TREE_UPDATE, update).code,
            ErrorCode::Conflict
        );
        let events = drain_events(&mut b, &mut vec![]);
        let [ServerMessage::Event { topic, payload, .. }] = events.as_slice() else {
            panic!("{events:?}")
        };
        assert_eq!(topic, TOPIC_TREE_CHANGED);
        assert_eq!(
            payload["workspaces"][0]["layout"]["panes"]["t"]["server_session"]["session_id"],
            terminal
        );
        assert!(!core.reap_sessions(u64::MAX, 604800));
        assert_eq!(core.sessions().len(), 1);
        assert_eq!(
            request_ok(&mut a, 5, METHOD_TREE_RETENTION, json!({"idle_days":2})),
            true
        );
        assert_eq!(
            request_ok(&mut a, 6, METHOD_TREE_DETACH, json!({"workspace_id":id})),
            true
        );
        let detached = request_ok(&mut b, 4, METHOD_TREE_ATTACH, attach.clone());
        let row = &detached["workspaces"][0];
        assert_eq!(row["attached"], false);
        assert!(row.get("layout").is_none());
        let time = row["last_active_at"].as_u64().unwrap();
        assert!(!core.reap_sessions(time + 172799, 604800));
        assert_eq!(core.sessions().len(), 1);
        assert!(!core.reap_sessions(time + 172800, 604800));
        assert!(core.sessions().is_empty());
        assert!(core.list_workspaces().is_empty());
        drop(a);
        drop(b);
        assert!(core.reap_sessions(u64::MAX, 604800));
        let restored = store();
        assert_eq!(
            restored.call(METHOD_WORKSPACE_OPEN, &open).unwrap()["id"],
            id
        );
        let view = restored.call(METHOD_TREE_ATTACH, &attach).unwrap();
        assert_eq!(view["idle_days"], 2);
        let layout = &view["workspaces"][0]["layout"];
        assert_eq!(layout["layout"]["tabs"][0]["active_pane"], "e");
        assert_eq!(layout["panes"]["d"]["commit"], "HEAD");
        assert!(layout["panes"]["t"].get("server_session").is_none());
    }

    #[test]
    fn session_rpcs_create_attach_input_delta_snapshot_ack_detach_close() {
        let core = Arc::new(Core::new());
        let _cleanup = SessionCleanup::new(&core);
        let mut connection = Connection::with_core(session_config(), Arc::clone(&core));

        let create_params = SessionCreateParams {
            cwd: None,
            label: Some("rpc-session".into()),
            cols: 80,
            rows: 24,
            scrollback: None,
        };
        let created: SessionCreateResult = serde_json::from_value(request_ok(
            &mut connection,
            1,
            METHOD_SESSION_CREATE,
            serde_json::to_value(&create_params).unwrap(),
        ))
        .unwrap();
        let session_id = created.session.session_id.clone();
        assert_eq!(created.session.label, "rpc-session");
        assert_eq!(created.session.cols, 80);
        assert_eq!(created.session.rows, 24);
        assert!(created.session.running);
        assert!(created.session.exit_code.is_none());

        let listed: SessionListResult = serde_json::from_value(request_ok(
            &mut connection,
            2,
            METHOD_SESSION_LIST,
            json!({}),
        ))
        .unwrap();
        assert!(
            listed
                .sessions
                .iter()
                .any(|session| session.session_id == session_id)
        );

        let first: TerminalSnapshotResult = serde_json::from_value(request_ok(
            &mut connection,
            3,
            METHOD_TERMINAL_SNAPSHOT,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert_eq!(first.generation, 1);
        assert_eq!(first.snapshot.cols, 80);
        assert_eq!(first.snapshot.rows, 24);
        assert_eq!(first.snapshot.cells.len(), 80 * 24);

        let attached: SessionAttachResult = serde_json::from_value(request_ok(
            &mut connection,
            4,
            METHOD_SESSION_ATTACH,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert_eq!(attached.mode, SessionAttachMode::Snapshot);
        assert!(attached.snapshot.is_some());
        assert_eq!(attached.generation, 1);
        let attach_seq = attached.seq;

        let input_params = SessionInputParams {
            session_id: session_id.clone(),
            input: SessionInput::bytes(b"echo cobdeck_rpc_marker\r"),
        };
        let ok: OperationResult = serde_json::from_value(request_ok(
            &mut connection,
            5,
            METHOD_SESSION_INPUT,
            serde_json::to_value(&input_params).unwrap(),
        ))
        .unwrap();
        assert!(ok.ok);

        let mut out = Vec::new();
        let mut deltas: Vec<TerminalDeltaEnvelope> = Vec::new();
        let mut marker_seen = false;
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut snapshot_id = 6;
        while Instant::now() < deadline && (!marker_seen || deltas.is_empty()) {
            for message in drain_events(&mut connection, &mut out) {
                if let ServerMessage::Event { topic, payload, .. } = message
                    && topic == TOPIC_TERMINAL_DELTA
                {
                    let envelope: TerminalDeltaEnvelope = serde_json::from_value(payload).unwrap();
                    assert_eq!(envelope.session_id, session_id);
                    assert_eq!(envelope.generation, 1);
                    assert!(envelope.seq > attach_seq);
                    if let Some(last) = deltas.last() {
                        assert!(envelope.seq > last.seq);
                    }
                    deltas.push(envelope);
                }
            }
            if !marker_seen {
                let snapshot: TerminalSnapshotResult = serde_json::from_value(request_ok(
                    &mut connection,
                    snapshot_id,
                    METHOD_TERMINAL_SNAPSHOT,
                    json!({ "session_id": session_id }),
                ))
                .unwrap();
                snapshot_id += 1;
                marker_seen = frame_text(&snapshot.snapshot).contains("cobdeck_rpc_marker");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(marker_seen, "shell did not echo the input marker");
        assert!(!deltas.is_empty(), "expected terminal.delta pushes");

        let acked = deltas.last().unwrap().seq;
        let ok: OperationResult = serde_json::from_value(request_ok(
            &mut connection,
            40,
            METHOD_SESSION_ACK,
            json!({ "session_id": session_id, "seq": acked }),
        ))
        .unwrap();
        assert!(ok.ok);
        let error = request_err(
            &mut connection,
            41,
            METHOD_SESSION_ACK,
            json!({ "session_id": session_id, "seq": acked + 1_000_000 }),
        );
        assert_eq!(error.code, ErrorCode::InvalidParams);

        let resumed: SessionAttachResult = serde_json::from_value(request_ok(
            &mut connection,
            42,
            METHOD_SESSION_ATTACH,
            json!({
                "session_id": session_id,
                "generation": 1,
                "last_acked_seq": acked,
            }),
        ))
        .unwrap();
        assert_eq!(resumed.mode, SessionAttachMode::Resume);
        assert!(resumed.snapshot.is_none());
        assert_eq!(resumed.generation, 1);
        let mut expected_seq = acked + 1;
        for delta in &resumed.deltas {
            assert_eq!(delta.seq, expected_seq);
            expected_seq += 1;
        }
        assert_eq!(expected_seq, resumed.seq + 1);

        let error = request_err(
            &mut connection,
            43,
            METHOD_SESSION_INPUT,
            json!({
                "session_id": session_id,
                "input": { "kind": "bytes", "data": "%%%" },
            }),
        );
        assert_eq!(error.code, ErrorCode::InvalidParams);

        let palette = json!({
            "ansi": (0..16).map(|i| json!({"r": i, "g": i, "b": i})).collect::<Vec<_>>(),
            "foreground": {"r": 1, "g": 2, "b": 3},
            "background": {"r": 4, "g": 5, "b": 6},
            "cursor": {"r": 7, "g": 8, "b": 9},
            "bright_foreground": {"r": 10, "g": 11, "b": 12},
            "dim_foreground": {"r": 13, "g": 14, "b": 15},
            "dim_background": {"r": 16, "g": 17, "b": 18},
        });
        let ok: OperationResult = serde_json::from_value(request_ok(
            &mut connection,
            44,
            METHOD_SESSION_SET_PALETTE,
            json!({ "session_id": session_id, "palette": palette }),
        ))
        .unwrap();
        assert!(ok.ok);

        let ok: OperationResult = serde_json::from_value(request_ok(
            &mut connection,
            45,
            METHOD_SESSION_DETACH,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert!(ok.ok);

        // Detached connections stop receiving pushes.
        let after_detach = SessionInputParams {
            session_id: session_id.clone(),
            input: SessionInput::bytes(b"echo after_detach\r"),
        };
        let _: OperationResult = serde_json::from_value(request_ok(
            &mut connection,
            46,
            METHOD_SESSION_INPUT,
            serde_json::to_value(&after_detach).unwrap(),
        ))
        .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(drain_events(&mut connection, &mut out).is_empty());

        let ok: OperationResult = serde_json::from_value(request_ok(
            &mut connection,
            47,
            METHOD_SESSION_CLOSE,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert!(ok.ok);
        let listed: SessionListResult = serde_json::from_value(request_ok(
            &mut connection,
            48,
            METHOD_SESSION_LIST,
            json!({}),
        ))
        .unwrap();
        assert!(listed.sessions.is_empty());
        let error = request_err(
            &mut connection,
            49,
            METHOD_SESSION_CLOSE,
            json!({ "session_id": session_id }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
        let error = request_err(
            &mut connection,
            50,
            METHOD_TERMINAL_SNAPSHOT,
            json!({ "session_id": session_id }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
        let error = request_err(
            &mut connection,
            51,
            METHOD_SESSION_DETACH,
            json!({ "session_id": session_id }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn session_resize_pushes_a_fresh_snapshot_generation() {
        let core = Arc::new(Core::new());
        let _cleanup = SessionCleanup::new(&core);
        let mut connection = Connection::with_core(session_config(), Arc::clone(&core));

        let created: SessionCreateResult = serde_json::from_value(request_ok(
            &mut connection,
            1,
            METHOD_SESSION_CREATE,
            json!({ "label": "resize", "cols": 80, "rows": 24 }),
        ))
        .unwrap();
        let session_id = created.session.session_id.clone();

        let attached: SessionAttachResult = serde_json::from_value(request_ok(
            &mut connection,
            2,
            METHOD_SESSION_ATTACH,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert_eq!(attached.mode, SessionAttachMode::Snapshot);
        assert_eq!(attached.generation, 1);

        let ok: OperationResult = serde_json::from_value(request_ok(
            &mut connection,
            3,
            METHOD_SESSION_RESIZE,
            json!({ "session_id": session_id, "cols": 100, "rows": 30 }),
        ))
        .unwrap();
        assert!(ok.ok);

        let mut out = Vec::new();
        let mut pushed: Option<TerminalSnapshotEnvelope> = None;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && pushed.is_none() {
            for message in drain_events(&mut connection, &mut out) {
                if let ServerMessage::Event { topic, payload, .. } = message
                    && topic == TOPIC_TERMINAL_SNAPSHOT
                {
                    pushed = Some(serde_json::from_value(payload).unwrap());
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let pushed = pushed.expect("resize pushed no snapshot");
        assert_eq!(pushed.session_id, session_id);
        assert_eq!(pushed.generation, 2);
        assert!(pushed.seq > attached.seq);
        assert_eq!(pushed.snapshot.cols, 100);
        assert_eq!(pushed.snapshot.rows, 30);
        assert_eq!(pushed.snapshot.cells.len(), 100 * 30);

        let after: TerminalSnapshotResult = serde_json::from_value(request_ok(
            &mut connection,
            4,
            METHOD_TERMINAL_SNAPSHOT,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert_eq!(after.generation, 2);
        assert!(after.seq >= pushed.seq);
        assert_eq!(after.snapshot.cols, 100);
        assert_eq!(after.snapshot.rows, 30);

        let stale: SessionAttachResult = serde_json::from_value(request_ok(
            &mut connection,
            5,
            METHOD_SESSION_ATTACH,
            json!({
                "session_id": session_id,
                "generation": 1,
                "last_acked_seq": attached.seq,
            }),
        ))
        .unwrap();
        assert_eq!(stale.mode, SessionAttachMode::Snapshot);
        assert_eq!(stale.generation, 2);
        assert!(stale.snapshot.is_some());

        let resumed: SessionAttachResult = serde_json::from_value(request_ok(
            &mut connection,
            6,
            METHOD_SESSION_ATTACH,
            json!({
                "session_id": session_id,
                "generation": pushed.generation,
                "last_acked_seq": pushed.seq,
            }),
        ))
        .unwrap();
        assert_eq!(resumed.mode, SessionAttachMode::Resume);
        assert!(resumed.snapshot.is_none());
        assert_eq!(resumed.generation, 2);
        let mut expected_seq = pushed.seq + 1;
        for delta in &resumed.deltas {
            assert_eq!(delta.seq, expected_seq);
            expected_seq += 1;
        }
        assert_eq!(expected_seq, resumed.seq + 1);
    }

    #[test]
    fn session_events_reach_other_attached_connections() {
        let core = Arc::new(Core::new());
        let _cleanup = SessionCleanup::new(&core);
        let mut creator = Connection::with_core(session_config(), Arc::clone(&core));
        let mut viewer = Connection::with_core(session_config(), Arc::clone(&core));

        let created: SessionCreateResult = serde_json::from_value(request_ok(
            &mut creator,
            1,
            METHOD_SESSION_CREATE,
            json!({ "label": "events", "cols": 80, "rows": 24 }),
        ))
        .unwrap();
        let session_id = created.session.session_id.clone();

        let attached: SessionAttachResult = serde_json::from_value(request_ok(
            &mut viewer,
            1,
            METHOD_SESSION_ATTACH,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert_eq!(attached.mode, SessionAttachMode::Snapshot);

        let ok: OperationResult = serde_json::from_value(request_ok(
            &mut creator,
            2,
            METHOD_SESSION_CLOSE,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert!(ok.ok);

        let event = wait_for_event(&mut viewer, Duration::from_secs(10), |message| {
            // Startup metadata can reach the viewer before the close event.
            let ServerMessage::Event { topic, payload, .. } = message else {
                return false;
            };
            topic == TOPIC_SESSION_EVENT
                && matches!(
                    serde_json::from_value::<SessionEventEnvelope>(payload.clone())
                        .unwrap()
                        .event,
                    SessionEventDto::Exited { .. }
                )
        });
        match event {
            ServerMessage::Event { payload, .. } => {
                let envelope: SessionEventEnvelope = serde_json::from_value(payload).unwrap();
                assert_eq!(envelope.session_id, session_id);
                assert!(matches!(
                    envelope.event,
                    SessionEventDto::Exited { code: None }
                ));
            }
            other => panic!("expected session.event push, got {other:?}"),
        }
    }

    #[test]
    fn session_outlives_its_connection_and_can_be_attached_again() {
        let core = Arc::new(Core::new());
        let _cleanup = SessionCleanup::new(&core);
        let session_id = {
            let mut first = Connection::with_core(session_config(), Arc::clone(&core));
            let created: SessionCreateResult = serde_json::from_value(request_ok(
                &mut first,
                1,
                METHOD_SESSION_CREATE,
                json!({ "label": "persist", "cols": 80, "rows": 24 }),
            ))
            .unwrap();
            let session_id = created.session.session_id;
            let attached: SessionAttachResult = serde_json::from_value(request_ok(
                &mut first,
                2,
                METHOD_SESSION_ATTACH,
                json!({ "session_id": session_id }),
            ))
            .unwrap();
            assert_eq!(attached.mode, SessionAttachMode::Snapshot);
            session_id
        };

        let mut second = Connection::with_core(session_config(), Arc::clone(&core));
        let listed: SessionListResult =
            serde_json::from_value(request_ok(&mut second, 1, METHOD_SESSION_LIST, json!({})))
                .unwrap();
        let listed_session = listed
            .sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .expect("session survives its first connection");
        assert!(!listed_session.attached);
        assert!(listed_session.detached_since.is_some());
        let snapshot: TerminalSnapshotResult = serde_json::from_value(request_ok(
            &mut second,
            2,
            METHOD_TERMINAL_SNAPSHOT,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert_eq!(snapshot.snapshot.cols, 80);
        let attached: SessionAttachResult = serde_json::from_value(request_ok(
            &mut second,
            3,
            METHOD_SESSION_ATTACH,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert_eq!(attached.mode, SessionAttachMode::Snapshot);
        assert!(attached.snapshot.is_some());
        let listed: SessionListResult =
            serde_json::from_value(request_ok(&mut second, 4, METHOD_SESSION_LIST, json!({})))
                .unwrap();
        assert!(
            listed
                .sessions
                .iter()
                .find(|session| session.session_id == session_id)
                .is_some_and(|session| session.attached && session.detached_since.is_none())
        );
        let ok: OperationResult = serde_json::from_value(request_ok(
            &mut second,
            5,
            METHOD_SESSION_CLOSE,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert!(ok.ok);
    }

    #[test]
    fn session_push_gap_resyncs_with_a_snapshot() {
        let core = Arc::new(Core::new());
        let _cleanup = SessionCleanup::new(&core);
        let mut connection = Connection::with_core(session_config(), Arc::clone(&core));
        let created: SessionCreateResult = serde_json::from_value(request_ok(
            &mut connection,
            1,
            METHOD_SESSION_CREATE,
            json!({ "label": "resync", "cols": 80, "rows": 24 }),
        ))
        .unwrap();
        let session_id = created.session.session_id.clone();
        let attached: SessionAttachResult = serde_json::from_value(request_ok(
            &mut connection,
            2,
            METHOD_SESSION_ATTACH,
            json!({ "session_id": session_id }),
        ))
        .unwrap();

        // Advance the authoritative state without polling the connection so
        // its attached cursor stays at `attached.seq`.
        let numeric_id = session_id.parse::<u64>().unwrap();
        core.sessions()
            .input(numeric_id, &SessionInput::bytes(b"echo resync_marker\r"))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if core
                .sessions()
                .try_snapshot(numeric_id)
                .is_some_and(|snapshot| snapshot.seq > attached.seq)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            core.sessions()
                .try_snapshot(numeric_id)
                .is_some_and(|snapshot| snapshot.seq > attached.seq),
            "authoritative state never advanced"
        );

        let gap_seq = attached.seq + 5;
        let push = SessionPush {
            session_id: session_id.clone(),
            seq: gap_seq,
            kind: SessionPushKind::Delta(TerminalDeltaEnvelope {
                session_id: session_id.clone(),
                generation: attached.generation,
                seq: gap_seq,
                delta: TerminalFrameDelta {
                    from_generation: 0,
                    to_generation: 0,
                    cells: Vec::new(),
                    wrapped_rows: None,
                    cursor: None,
                    display_offset: None,
                    history_size: None,
                    modes: None,
                    hyperlinks: None,
                    row_timestamps: None,
                },
            }),
        };
        let mut out = Vec::new();
        connection.apply_session_push(push, &mut out).unwrap();
        let replies = messages(&out);
        assert_eq!(replies.len(), 1);
        match &replies[0] {
            ServerMessage::Event { topic, payload, .. } => {
                assert_eq!(topic, TOPIC_TERMINAL_SNAPSHOT);
                let envelope: TerminalSnapshotEnvelope =
                    serde_json::from_value(payload.clone()).unwrap();
                assert_eq!(envelope.session_id, session_id);
                assert_eq!(envelope.generation, attached.generation);
                assert_eq!(envelope.snapshot.cols, 80);
            }
            other => panic!("expected snapshot push, got {other:?}"),
        }
    }

    #[test]
    fn session_rpcs_report_invalid_params_and_not_found() {
        let mut connection = Connection::new(session_config());
        let error = request_err(
            &mut connection,
            1,
            METHOD_SESSION_CREATE,
            json!({ "cols": 80 }),
        );
        assert_eq!(error.code, ErrorCode::InvalidParams);
        let error = request_err(
            &mut connection,
            2,
            METHOD_SESSION_CREATE,
            json!({ "cols": 0, "rows": 24 }),
        );
        assert_eq!(error.code, ErrorCode::InvalidParams);
        let error = request_err(
            &mut connection,
            3,
            METHOD_SESSION_ATTACH,
            json!({ "session_id": "missing" }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
        let error = request_err(
            &mut connection,
            4,
            METHOD_TERMINAL_SNAPSHOT,
            json!({ "session_id": "999999" }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
        let error = request_err(
            &mut connection,
            5,
            METHOD_SESSION_INPUT,
            json!({
                "session_id": "999999",
                "input": { "kind": "bytes", "data": "aGk=" },
            }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
        let error = request_err(
            &mut connection,
            6,
            METHOD_SESSION_ACK,
            json!({ "session_id": "999999", "seq": 1 }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
        let error = request_err(
            &mut connection,
            7,
            METHOD_SESSION_RESIZE,
            json!({ "session_id": "999999", "cols": 0, "rows": 24 }),
        );
        assert_eq!(error.code, ErrorCode::InvalidParams);
        let error = request_err(
            &mut connection,
            8,
            METHOD_SESSION_RESIZE,
            json!({ "session_id": "999999", "cols": 80, "rows": 24 }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
        let error = request_err(
            &mut connection,
            9,
            METHOD_SESSION_SET_PALETTE,
            json!({ "session_id": "999999" }),
        );
        assert_eq!(error.code, ErrorCode::InvalidParams);
        let error = request_err(
            &mut connection,
            10,
            METHOD_SESSION_DETACH,
            json!({ "session_id": "999999" }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn default_config_advertises_agent_capability() {
        let capabilities = ServerConfig::new().capabilities;
        assert!(capabilities.contains(&CAPABILITY_AGENT.to_string()));
        assert!(capabilities.contains(&CAPABILITY_SESSION.to_string()));
        assert!(capabilities.contains(&CAPABILITY_TERMINAL.to_string()));
    }

    #[test]
    fn handshake_welcome_advertises_agent_capability() {
        let mut wire = Vec::new();
        write_message(&mut wire, &hello()).unwrap();
        write_message(&mut wire, &ClientMessage::Goodbye).unwrap();
        let mut output = Vec::new();
        run_blocking(&mut Cursor::new(wire), &mut output, ServerConfig::new()).unwrap();
        let replies = messages(&output);
        match &replies[0] {
            ServerMessage::Welcome { capabilities, .. } => {
                assert!(capabilities.contains(&CAPABILITY_AGENT.to_string()));
            }
            other => panic!("expected welcome, got {other:?}"),
        }
    }

    #[test]
    fn agent_rpcs_list_snapshot_and_terminal_projection() {
        let core = Arc::new(Core::new());
        let _cleanup = SessionCleanup::new(&core);
        let mut connection = Connection::with_core(session_config(), Arc::clone(&core));
        let created: SessionCreateResult = serde_json::from_value(request_ok(
            &mut connection,
            1,
            METHOD_SESSION_CREATE,
            json!({ "label": "agent-rpc", "cols": 80, "rows": 24 }),
        ))
        .unwrap();
        let session_id = created.session.session_id.clone();

        let listed: AgentListResult =
            serde_json::from_value(request_ok(&mut connection, 2, METHOD_AGENT_LIST, json!({})))
                .unwrap();
        let entry = listed
            .agents
            .iter()
            .find(|snapshot| snapshot.session_id == session_id)
            .expect("agent list entry");
        assert_eq!(entry.agent, None, "shell keeps the terminal projection");
        assert!(entry.seq >= 1);
        assert!(entry.running);
        assert!(entry.pending.is_empty());

        let snapshot: AgentSnapshot = serde_json::from_value(request_ok(
            &mut connection,
            3,
            METHOD_AGENT_SNAPSHOT,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert_eq!(snapshot.session_id, session_id);
        assert_eq!(snapshot.agent, None);
        assert!(snapshot.seq >= entry.seq);

        let error = request_err(
            &mut connection,
            4,
            METHOD_AGENT_SNAPSHOT,
            json!({ "session_id": "missing" }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
        let error = request_err(
            &mut connection,
            5,
            METHOD_AGENT_SNAPSHOT,
            json!({ "session_id": "999999" }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
        let error = request_err(&mut connection, 6, METHOD_AGENT_SNAPSHOT, json!({}));
        assert_eq!(error.code, ErrorCode::InvalidParams);
    }

    #[test]
    fn agent_respond_resolves_pending_and_pushes_agent_changed() {
        let core = Arc::new(Core::new());
        let _cleanup = SessionCleanup::new(&core);
        let mut connection = Connection::with_core(session_config(), Arc::clone(&core));
        let created: SessionCreateResult = serde_json::from_value(request_ok(
            &mut connection,
            1,
            METHOD_SESSION_CREATE,
            json!({ "label": "agent-push", "cols": 80, "rows": 24 }),
        ))
        .unwrap();
        let session_id = created.session.session_id.clone();
        let numeric_id: u64 = session_id.parse().unwrap();

        let initial: AgentSnapshot = serde_json::from_value(request_ok(
            &mut connection,
            2,
            METHOD_AGENT_SNAPSHOT,
            json!({ "session_id": session_id }),
        ))
        .unwrap();

        // Unknown session id reports not_found and writes nothing.
        let error = request_err(
            &mut connection,
            3,
            METHOD_AGENT_RESPOND,
            json!({
                "session_id": "999999",
                "interaction_id": "p-1",
                "input": { "kind": "text", "text": "allow" }
            }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);

        let reported = core
            .agents()
            .report_pending(numeric_id, "p-1", "permission", "Allow edit?")
            .expect("report pending");
        assert_eq!(reported.pending.len(), 1);
        assert!(reported.seq > initial.seq);

        // Unknown interaction id reports not_found and leaves the queue intact.
        let error = request_err(
            &mut connection,
            4,
            METHOD_AGENT_RESPOND,
            json!({
                "session_id": session_id,
                "interaction_id": "missing",
                "input": { "kind": "text", "text": "allow" }
            }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);

        let mut out = Vec::new();
        let pushed = drain_events(&mut connection, &mut out);
        let event = pushed
            .iter()
            .find_map(|message| match message {
                ServerMessage::Event {
                    topic,
                    seq,
                    payload,
                } if topic == TOPIC_AGENT_CHANGED => Some((*seq, payload.clone())),
                _ => None,
            })
            .expect("agent.changed push");
        assert_eq!(event.0, reported.seq);
        let envelope: AgentChangedEnvelope = serde_json::from_value(event.1).unwrap();
        assert_eq!(envelope.session_id, session_id);
        assert_eq!(envelope.seq, reported.seq);
        assert_eq!(envelope.snapshot, reported);

        let still_pending: AgentSnapshot = serde_json::from_value(request_ok(
            &mut connection,
            5,
            METHOD_AGENT_SNAPSHOT,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert_eq!(
            still_pending
                .pending
                .iter()
                .map(|pending| pending.id.as_str())
                .collect::<Vec<_>>(),
            vec!["p-1"]
        );

        // Respond resolves the entry once, writes the reply and returns the
        // resulting snapshot.
        let responded: AgentRespondResult = serde_json::from_value(request_ok(
            &mut connection,
            6,
            METHOD_AGENT_RESPOND,
            json!({
                "session_id": session_id,
                "interaction_id": "p-1",
                "input": { "kind": "text", "text": "" }
            }),
        ))
        .unwrap();
        assert!(responded.snapshot.pending.is_empty());
        assert!(responded.snapshot.seq > still_pending.seq);

        let mut out = Vec::new();
        let mut matched = None;
        for message in drain_events(&mut connection, &mut out) {
            if let ServerMessage::Event {
                topic,
                seq,
                payload,
            } = message
            {
                if topic == TOPIC_AGENT_CHANGED {
                    let envelope: AgentChangedEnvelope = serde_json::from_value(payload).unwrap();
                    assert_eq!(envelope.session_id, session_id);
                    assert_eq!(envelope.seq, seq);
                    if envelope.seq == responded.snapshot.seq {
                        matched = Some(envelope);
                    }
                }
            }
        }
        assert_eq!(matched.expect("respond push").snapshot, responded.snapshot);

        // A repeated respond is not_found.
        let error = request_err(
            &mut connection,
            7,
            METHOD_AGENT_RESPOND,
            json!({
                "session_id": session_id,
                "interaction_id": "p-1",
                "input": { "kind": "text", "text": "" }
            }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn agent_seen_acknowledges_session_and_reports_errors() {
        let core = Arc::new(Core::new());
        let _cleanup = SessionCleanup::new(&core);
        let mut connection = Connection::with_core(session_config(), Arc::clone(&core));
        let created: SessionCreateResult = serde_json::from_value(request_ok(
            &mut connection,
            1,
            METHOD_SESSION_CREATE,
            json!({ "label": "agent-seen", "cols": 80, "rows": 24 }),
        ))
        .unwrap();
        let session_id = created.session.session_id.clone();

        let initial: AgentSnapshot = serde_json::from_value(request_ok(
            &mut connection,
            2,
            METHOD_AGENT_SNAPSHOT,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert!(!initial.finished_unread);

        // A valid acknowledgement returns the generic operation result, not a
        // snapshot.
        let acknowledged = request_ok(
            &mut connection,
            3,
            METHOD_AGENT_SEEN,
            json!({ "session_id": session_id }),
        );
        assert_eq!(acknowledged, json!({ "ok": true }));
        assert!(acknowledged.get("snapshot").is_none());

        let after: AgentSnapshot = serde_json::from_value(request_ok(
            &mut connection,
            4,
            METHOD_AGENT_SNAPSHOT,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert!(!after.finished_unread);

        // Unknown sessions report not_found; malformed parameters report
        // invalid_params.
        let error = request_err(
            &mut connection,
            5,
            METHOD_AGENT_SEEN,
            json!({ "session_id": "999999" }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
        let error = request_err(
            &mut connection,
            6,
            METHOD_AGENT_SEEN,
            json!({ "session_id": "missing" }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
        let error = request_err(&mut connection, 7, METHOD_AGENT_SEEN, json!({}));
        assert_eq!(error.code, ErrorCode::InvalidParams);
    }

    #[test]
    fn default_config_advertises_host_capability() {
        let capabilities = ServerConfig::new().capabilities;
        assert!(capabilities.contains(&CAPABILITY_HOST.to_string()));
        assert!(capabilities.contains(&CAPABILITY_AGENT.to_string()));
    }

    #[test]
    fn handshake_welcome_advertises_host_capability() {
        let mut wire = Vec::new();
        write_message(&mut wire, &hello()).unwrap();
        write_message(&mut wire, &ClientMessage::Goodbye).unwrap();
        let mut output = Vec::new();
        run_blocking(&mut Cursor::new(wire), &mut output, ServerConfig::new()).unwrap();
        let replies = messages(&output);
        match &replies[0] {
            ServerMessage::Welcome { capabilities, .. } => {
                assert!(capabilities.contains(&CAPABILITY_HOST.to_string()));
            }
            other => panic!("expected welcome, got {other:?}"),
        }
    }

    #[test]
    fn host_info_defaults_to_non_empty_server_home() {
        let mut connection = Connection::new(config());
        let info: HostInfoResult =
            serde_json::from_value(request_ok(&mut connection, 1, METHOD_HOST_INFO, json!({})))
                .unwrap();
        assert!(!info.home.is_empty());
        assert_eq!(info.home, server_host_home().display().to_string());
    }

    #[test]
    fn host_rpcs_report_info_list_dirs_and_canonicalize() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::create_dir(root.join("Docs")).unwrap();
        std::fs::write(root.join("readme.txt"), b"x").unwrap();

        let core = Arc::new(Core::new().with_home_dir(root.clone()));
        let mut connection = Connection::with_core(config(), core);

        let info: HostInfoResult =
            serde_json::from_value(request_ok(&mut connection, 1, METHOD_HOST_INFO, json!({})))
                .unwrap();
        assert_eq!(info.home, root.display().to_string());

        let listing: HostListDirsResult = serde_json::from_value(request_ok(
            &mut connection,
            2,
            METHOD_HOST_LIST_DIRS,
            json!({ "path": root.display().to_string() }),
        ))
        .unwrap();
        assert_eq!(listing.path, root.display().to_string());
        let names: Vec<&str> = listing
            .dirs
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, ["Docs", "src"]);
        assert_eq!(
            listing.dirs[0].path,
            root.join("Docs").display().to_string()
        );

        let canonical: HostDirResult = serde_json::from_value(request_ok(
            &mut connection,
            3,
            METHOD_HOST_CANONICAL_DIR,
            json!({ "path": root.join("src").display().to_string() }),
        ))
        .unwrap();
        assert_eq!(canonical.path, root.join("src").display().to_string());

        let error = request_err(
            &mut connection,
            4,
            METHOD_HOST_CANONICAL_DIR,
            json!({ "path": "relative" }),
        );
        assert_eq!(error.code, ErrorCode::InvalidParams);
        let error = request_err(
            &mut connection,
            5,
            METHOD_HOST_LIST_DIRS,
            json!({ "path": root.join("readme.txt").display().to_string() }),
        );
        assert_eq!(error.code, ErrorCode::NotADirectory);
        let error = request_err(
            &mut connection,
            6,
            METHOD_HOST_LIST_DIRS,
            json!({ "path": root.join("missing").display().to_string() }),
        );
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn chat_discovery_returns_launchers_without_version_probes() {
        let mut connection = Connection::with_core(session_config(), Arc::new(Core::new()));
        let mut out = Vec::new();
        connection.on_message(hello(), &mut out).unwrap();
        let immediate =
            connection.handle_request(2, METHOD_AGENT_DISCOVER, &json!({"for_chat": true}));
        assert!(immediate.is_none());
        wait_for_jobs(&mut connection, &mut out);

        let replies = messages(&out);
        let index = response_index(&replies, 2).expect("chat discovery response");
        let ServerMessage::Response {
            result: Some(value),
            error: None,
            ..
        } = &replies[index]
        else {
            panic!("chat discovery failed: {:?}", replies[index]);
        };
        let result: AgentDiscoveryResult = serde_json::from_value(value.clone()).unwrap();
        assert!(!result.agents.is_empty());
        for entry in result.agents {
            assert_eq!(entry.version, None, "{}", entry.id);
            assert_eq!(entry.installed, entry.path.is_some(), "{}", entry.id);
            assert_ne!(entry.health, AgentHealthDto::ProbeFailed, "{}", entry.id);
        }
    }

    #[test]
    fn agent_discover_runs_on_a_background_worker() {
        let core = Arc::new(Core::new());
        let mut connection = Connection::with_core(session_config(), Arc::clone(&core));
        let mut out = Vec::new();
        connection.on_message(hello(), &mut out).unwrap();

        let immediate = connection.handle_request(2, METHOD_AGENT_DISCOVER, &json!({}));
        assert!(
            immediate.is_none(),
            "agent.discover must be deferred to a background worker"
        );
        wait_for_jobs(&mut connection, &mut out);

        let replies = messages(&out);
        let index = response_index(&replies, 2).expect("agent.discover response");
        match &replies[index] {
            ServerMessage::Response {
                id: 2,
                result: Some(value),
                error: None,
            } => {
                let result: AgentDiscoveryResult = serde_json::from_value(value.clone()).unwrap();
                assert!(
                    !result.agents.is_empty(),
                    "agent.discover must return the registry entries"
                );
                let mut seen = HashSet::new();
                for entry in &result.agents {
                    assert!(seen.insert(entry.id.clone()), "duplicate id {}", entry.id);
                    if entry.installed {
                        assert!(
                            entry.path.as_deref().is_some_and(|path| !path.is_empty()),
                            "installed agent {} must report a path",
                            entry.id
                        );
                        assert!(
                            matches!(
                                entry.health,
                                AgentHealthDto::Ok | AgentHealthDto::ProbeFailed
                            ),
                            "unexpected health for {}: {:?}",
                            entry.id,
                            entry.health
                        );
                    } else {
                        assert_eq!(entry.path, None, "{}", entry.id);
                        assert_eq!(entry.version, None, "{}", entry.id);
                        assert_eq!(entry.health, AgentHealthDto::Missing, "{}", entry.id);
                    }
                }
            }
            other => panic!("expected agent.discover result, got {other:?}"),
        }
    }
}
