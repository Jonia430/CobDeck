//! `cobdeck-server` protocol engine.
//!
//! The binary exposes stdin/stdout (`--stdio`) as one protocol connection.
//! [`Connection`] is transport-agnostic so the same state machine can later
//! back a Unix-socket listener without changing message handling.

pub mod state;

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cob_server_core::{Core, EventDrain, EventStream, LaggedEvents};
use cob_server_protocol::{
    CAPABILITY_ECHO, CAPABILITY_EVENTS, CAPABILITY_FILES, CAPABILITY_GIT, CAPABILITY_HEALTH,
    CAPABILITY_SEARCH, CAPABILITY_WORKSPACE, ClientMessage, DEFAULT_HEARTBEAT_INTERVAL_MS,
    ErrorCode, EventsLaggedPayload, HealthResult, METHOD_EVENTS_SUBSCRIBE,
    METHOD_EVENTS_UNSUBSCRIBE, METHOD_FILES_FIND, METHOD_FILES_SEARCH, PROTOCOL_VERSION,
    PlatformInfo, ProtocolError, ServerInfo, ServerMessage, SubscribeEventsParams,
    SubscribeEventsResult, TOPIC_EVENTS_LAGGED, UnsubscribeEventsParams, UnsubscribeEventsResult,
    decode, echo_payload, write_message,
};

/// How many heartbeat intervals may pass without a pong before the server
/// treats the peer as gone.
pub const HEARTBEAT_MISS_LIMIT: u32 = 3;

/// Upper bound on how long a connection waits between drains while at least
/// one `files.search` or `files.find` request runs on a worker thread. Keeping
/// the wait short lets completed responses reach the client promptly without
/// delaying heartbeats.
const SEARCH_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Static configuration of one server process.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub server_version: String,
    pub platform: PlatformInfo,
    pub capabilities: Vec<String>,
    pub heartbeat_interval: Duration,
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
                CAPABILITY_GIT.to_string(),
                CAPABILITY_EVENTS.to_string(),
                CAPABILITY_SEARCH.to_string(),
            ],
            heartbeat_interval: Duration::from_millis(DEFAULT_HEARTBEAT_INTERVAL_MS),
        }
    }

    pub fn with_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.heartbeat_interval = interval;
        self
    }

    /// One-shot description printed by `--info`.
    pub fn info(&self) -> ServerInfo {
        ServerInfo {
            server_version: self.server_version.clone(),
            protocol_version: PROTOCOL_VERSION,
            platform: self.platform.clone(),
            capabilities: self.capabilities.clone(),
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self::new()
    }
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
/// In-flight `files.search` and `files.find` requests register a token by
/// request id. A `Cancel` message decoded on the reader thread flips that
/// token immediately instead of waiting for the connection loop to finish
/// the synchronous search. Cancels for ids that have not registered yet are
/// remembered and applied when the request reaches the loop; cancels for
/// unknown or already finished ids have no effect on the connection.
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

    fn finish(&self, id: u64) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active.remove(&id);
        state.early.remove(&id);
    }

    /// Drop a remembered early cancel for an id that has no active search.
    /// In-flight searches keep their entry until the worker thread finishes
    /// and calls [`Self::finish`].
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

/// One `files.search` or `files.find` request running on a worker thread.
/// The response is written only by the connection loop, in the order tasks
/// are observed as finished. Dropping the receiver lets the worker finish its
/// current step and exit without panicking when the connection closes.
struct PendingSearch {
    id: u64,
    receiver: Receiver<Result<serde_json::Value, ProtocolError>>,
}

/// State machine for one client connection.
pub struct Connection {
    config: ServerConfig,
    core: Arc<Core>,
    subscriptions: HashMap<String, TopicFilter>,
    events_rx: Option<EventStream>,
    event_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    cancel_registry: CancelRegistry,
    pending_searches: Vec<PendingSearch>,
    started: Instant,
    handshaked: bool,
    awaiting_pong: Option<u64>,
    ping_sent_at: Instant,
    next_ping_at: Instant,
    next_ping_id: u64,
}

impl Connection {
    pub fn new(config: ServerConfig) -> Self {
        Self::with_core(config, Arc::new(Core::new()))
    }

    /// Build a connection over an existing workspace core.
    pub fn with_core(config: ServerConfig, core: Arc<Core>) -> Self {
        let now = Instant::now();
        let interval = config.heartbeat_interval;
        Self {
            config,
            core,
            subscriptions: HashMap::new(),
            events_rx: None,
            event_wake: None,
            cancel_registry: CancelRegistry::new(),
            pending_searches: Vec::new(),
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
    /// loop is still blocked in it.
    pub fn set_cancel_registry(&mut self, registry: CancelRegistry) {
        self.cancel_registry = registry;
    }

    /// Write any pending events for subscribed workspaces and topics.
    pub fn poll_events<W: Write>(
        &mut self,
        out: &mut W,
    ) -> Result<Progress, cob_server_protocol::FrameError> {
        let Some(events_rx) = self.events_rx.as_ref() else {
            return Ok(Progress::Continue);
        };
        let drain = events_rx.drain();
        self.write_drain(out, drain)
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

    pub fn is_handshaked(&self) -> bool {
        self.handshaked
    }

    /// Handle one decoded client message, then write any background search
    /// responses that are already ready.
    pub fn on_message<W: Write>(
        &mut self,
        message: ClientMessage,
        out: &mut W,
    ) -> Result<Progress, cob_server_protocol::FrameError> {
        let progress = self.handle_message(message, out)?;
        if progress == Progress::Continue {
            self.drain_completed_searches(out)?;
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
                if let Some(response) = self.handle_request(id, &method, &params) {
                    // Any early-cancel entry for this id is stale once the
                    // request has finished synchronously; drop it so the
                    // registry never retains finished/unknown ids. Deferred
                    // searches are cleaned up by their worker thread.
                    self.cancel_registry.finish(id);
                    write_message(out, &response)?;
                }
                Ok(Progress::Continue)
            }
            ClientMessage::Cancel { id } => {
                // The reader thread already flipped any active token. The
                // request frame for this id (if any) preceded this message in
                // stream order, so an entry with no active search is for an
                // unknown or finished id; discard it to keep the registry
                // bounded while leaving in-flight searches to their worker.
                self.cancel_registry.discard_early(id);
                if !self.handshaked {
                    return self.protocol_error(
                        out,
                        ErrorCode::HandshakeRequired,
                        "send hello first",
                    );
                }
                // The transport reader flips the token as soon as it decodes
                // the cancel; a cancel for an unknown, finished transition,
                // or completed search has no further effect.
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

    /// Periodic work: write finished background search responses, send
    /// heartbeat pings, and detect missed pongs.
    pub fn on_tick<W: Write>(
        &mut self,
        now: Instant,
        out: &mut W,
    ) -> Result<Progress, cob_server_protocol::FrameError> {
        self.drain_completed_searches(out)?;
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

    /// Write responses for background searches that have already finished.
    /// Only the connection loop calls this, so stdout writes stay on one
    /// thread; tasks still running remain queued for a later drain.
    fn drain_completed_searches<W: Write>(
        &mut self,
        out: &mut W,
    ) -> Result<(), cob_server_protocol::FrameError> {
        let pending = std::mem::take(&mut self.pending_searches);
        for task in pending {
            match task.receiver.try_recv() {
                Ok(Ok(value)) => {
                    write_message(out, &ServerMessage::response_ok(task.id, value))?;
                }
                Ok(Err(error)) => {
                    write_message(out, &ServerMessage::response_err(task.id, error))?;
                }
                Err(TryRecvError::Empty) => {
                    self.pending_searches.push(task);
                }
                Err(TryRecvError::Disconnected) => {
                    write_message(
                        out,
                        &ServerMessage::response_err(
                            task.id,
                            ProtocolError::new(
                                ErrorCode::Internal,
                                "search worker terminated without a response",
                            ),
                        ),
                    )?;
                }
            }
        }
        Ok(())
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
        if self.pending_searches.is_empty() {
            heartbeat
        } else {
            // Poll for finished background searches promptly; this also lets
            // the loop serve heartbeats while a search is still running.
            heartbeat.min(SEARCH_POLL_INTERVAL)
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
    /// background search worker; the response is written later when the
    /// worker finishes.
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
            METHOD_EVENTS_SUBSCRIBE => Some(self.subscribe_events(id, params)),
            METHOD_EVENTS_UNSUBSCRIBE => Some(self.unsubscribe_events(id, params)),
            other if other == METHOD_FILES_SEARCH || other == METHOD_FILES_FIND => {
                self.spawn_search(id, other, params);
                None
            }
            other => Some(match self.core.call(other, params) {
                Ok(value) => ServerMessage::response_ok(id, value),
                Err(error) => ServerMessage::response_err(id, error),
            }),
        }
    }

    /// Run a cancellable search on its own worker thread. The connection
    /// thread stays free to serve other requests, pings, and heartbeats.
    /// There is deliberately no cap on concurrent search workers; each is a
    /// plain OS thread that exits once its search completes or is cancelled.
    fn spawn_search(&mut self, id: u64, method: &str, params: &serde_json::Value) {
        // Register before spawning so a cancel already seen by the reader
        // thread is observed as pre-cancelled by the worker.
        let token = self.cancel_registry.register(id);
        let registry = self.cancel_registry.clone();
        let core = Arc::clone(&self.core);
        let method = method.to_string();
        let params = params.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = core.call_cancellable(&method, &params, Some(token.signal()));
            registry.finish(id);
            // The connection may already be gone; dropping the receiver is
            // the normal way a search is abandoned on close.
            let _ = tx.send(result);
        });
        self.pending_searches
            .push(PendingSearch { id, receiver: rx });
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
        // finishes pending searches before reading the next frame; this keeps
        // its responses ordered like the former synchronous execution.
        while !connection.pending_searches.is_empty() {
            std::thread::sleep(Duration::from_millis(2));
            connection.drain_completed_searches(writer)?;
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

    /// Poll `on_tick` until every pending background search wrote its
    /// response. Bounded so a stalled worker fails the test instead of
    /// hanging.
    fn wait_for_searches<W: Write>(connection: &mut Connection, out: &mut W) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !connection.pending_searches.is_empty() {
            connection.on_tick(Instant::now(), out).unwrap();
            if Instant::now() >= deadline {
                panic!(
                    "timed out waiting for {} background search(es)",
                    connection.pending_searches.len()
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
        wait_for_searches(&mut connection, &mut out);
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
        assert_eq!(connection.pending_searches.len(), 1);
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

        wait_for_searches(&mut connection, &mut out);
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
        wait_for_searches(&mut connection, &mut out);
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
        wait_for_searches(&mut connection, &mut out);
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
}
