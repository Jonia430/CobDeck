//! In-process local session host.
//!
//! [`SessionHost`] is the single authoritative registry for server-side local
//! session lifecycle. It creates real PTY sessions through
//! `cob_session::spawn_local`, pumps each session's immutable frames into an
//! authoritative snapshot/delta sequence, and exposes create, list, attach,
//! snapshot, input, resize, ack, palette and close without copying any terminal
//! or process logic.
//!
//! Each session keeps one authoritative frame, a monotonic `seq` and a bounded
//! retention window of recent deltas inside its current `generation`. A
//! generation changes whenever delta continuity is broken (a dimension change),
//! and the host then pushes a fresh snapshot instead of a delta. Attached
//! connections consume pushes through [`SessionStream`]s; a session lives
//! independently of any open workspace and of the client connections.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_channel::Receiver as AsyncReceiver;
use cob_server_protocol::{
    AgentSnapshot, ErrorCode, ProtocolError, SessionAttachMode, SessionAttachParams,
    SessionAttachResult, SessionCreateParams, SessionCreateResult, SessionEventDto,
    SessionEventEnvelope, SessionInfo, SessionInput, SessionListResult, TOPIC_SESSION_EVENT,
    TOPIC_TERMINAL_DELTA, TOPIC_TERMINAL_SNAPSHOT, TerminalDeltaEnvelope, TerminalFrame,
    TerminalFrameDelta, TerminalPalette, TerminalSnapshotEnvelope, TerminalSnapshotResult,
    decode_input_bytes,
};
use cob_session::{SessionConfig, SessionEvent, SessionHandle, SessionId, spawn_local};
use cob_term_core::{Frame, FrameDelta};

use crate::agents::AgentHost;

/// Maximum number of terminal deltas retained per session for `session.attach`
/// resume. Older deltas are dropped; a client whose acknowledged sequence is
/// behind the window receives a snapshot instead.
pub const DELTA_RETENTION_LIMIT: usize = 256;
/// Maximum number of session pushes queued for one connection before older
/// pushes are dropped and the connection is told to resync from a snapshot.
pub const SESSION_PUSH_QUEUE_LIMIT: usize = 256;
/// How long `terminal.snapshot` waits for the actor's initial frame before
/// reporting that the session has no frame yet.
const INITIAL_FRAME_TIMEOUT: Duration = Duration::from_secs(2);

/// Failure while creating or addressing a hosted session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionHostError {
    /// `cob_session::spawn_local` failed to start the local process.
    Spawn(String),
    /// No session with this id is registered.
    NotFound(SessionId),
    /// A request parameter is malformed for the session host.
    InvalidParams(String),
    /// The session exists but has not published a frame yet.
    NoFrame(SessionId),
}

impl fmt::Display for SessionHostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(message) => write!(f, "failed to spawn session: {message}"),
            Self::NotFound(id) => write!(f, "session not found: {id}"),
            Self::InvalidParams(message) => write!(f, "{message}"),
            Self::NoFrame(id) => write!(f, "session has no frame yet: {id}"),
        }
    }
}

impl std::error::Error for SessionHostError {}

impl From<SessionHostError> for ProtocolError {
    fn from(error: SessionHostError) -> Self {
        match error {
            SessionHostError::Spawn(message) => ProtocolError::new(ErrorCode::Internal, message),
            SessionHostError::NotFound(id) => {
                ProtocolError::new(ErrorCode::NotFound, format!("session not found: {id}"))
            }
            SessionHostError::InvalidParams(message) => {
                ProtocolError::new(ErrorCode::InvalidParams, message)
            }
            SessionHostError::NoFrame(id) => ProtocolError::new(
                ErrorCode::Conflict,
                format!("session has no frame yet: {id}"),
            ),
        }
    }
}

/// Kind of push sent to attached connections.
#[derive(Clone, Debug, PartialEq)]
pub enum SessionPushKind {
    Delta(TerminalDeltaEnvelope),
    Snapshot(TerminalSnapshotEnvelope),
    Event(SessionEventEnvelope),
}

/// One session push addressed to attached connections.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionPush {
    pub session_id: String,
    /// Sequence carried by the transport event envelope (`seq`).
    pub seq: u64,
    pub kind: SessionPushKind,
}

impl SessionPush {
    /// Event topic this push is written on.
    pub fn topic(&self) -> &'static str {
        match &self.kind {
            SessionPushKind::Delta(_) => TOPIC_TERMINAL_DELTA,
            SessionPushKind::Snapshot(_) => TOPIC_TERMINAL_SNAPSHOT,
            SessionPushKind::Event(_) => TOPIC_SESSION_EVENT,
        }
    }

    /// Wire payload of this push.
    pub fn payload(&self) -> Result<serde_json::Value, serde_json::Error> {
        match &self.kind {
            SessionPushKind::Delta(envelope) => serde_json::to_value(envelope),
            SessionPushKind::Snapshot(result) => serde_json::to_value(result),
            SessionPushKind::Event(envelope) => serde_json::to_value(envelope),
        }
    }
}

/// Result of draining one connection's live session push stream.
#[derive(Debug, Default)]
pub struct SessionPushDrain {
    /// Queued pushes in publication order.
    pub pushes: Vec<SessionPush>,
    /// Session ids whose queued pushes were dropped because the stream filled;
    /// attached consumers resync those sessions from a fresh snapshot.
    pub lagged: Vec<String>,
}

/// Live push stream for one connection.
pub struct SessionStream {
    state: Arc<Mutex<SessionStreamState>>,
}

impl SessionStream {
    /// Remove and return queued pushes plus sessions that lost pushes.
    pub fn drain(&self) -> SessionPushDrain {
        let mut state = lock_unpoisoned(&self.state);
        let pushes = state.queue.drain(..).collect();
        let lagged = std::mem::take(&mut state.dropped).into_iter().collect();
        SessionPushDrain { pushes, lagged }
    }
}

#[derive(Default)]
struct SessionStreamState {
    queue: VecDeque<SessionPush>,
    dropped: BTreeSet<String>,
}

impl SessionStreamState {
    fn push(&mut self, push: SessionPush, limit: usize) {
        if self.queue.len() >= limit.max(1) {
            if let Some(dropped) = self.queue.pop_front() {
                self.dropped.insert(dropped.session_id);
            }
        }
        self.queue.push_back(push);
    }
}

type WakeCallback = Arc<dyn Fn() + Send + Sync>;

struct SessionSubscriber {
    state: Weak<Mutex<SessionStreamState>>,
    wake: Option<WakeCallback>,
}

struct SessionBroadcast {
    subscribers: Mutex<Vec<SessionSubscriber>>,
    queue_limit: usize,
}

impl SessionBroadcast {
    fn new(queue_limit: usize) -> Self {
        Self {
            subscribers: Mutex::new(Vec::new()),
            queue_limit,
        }
    }

    fn subscribe(&self, wake: Option<WakeCallback>) -> SessionStream {
        let state = Arc::new(Mutex::new(SessionStreamState::default()));
        let mut subscribers = lock_unpoisoned(&self.subscribers);
        subscribers.retain(|subscriber| subscriber.state.strong_count() > 0);
        subscribers.push(SessionSubscriber {
            state: Arc::downgrade(&state),
            wake,
        });
        SessionStream { state }
    }

    fn publish(&self, push: SessionPush) {
        let mut subscribers = lock_unpoisoned(&self.subscribers);
        subscribers.retain(|subscriber| {
            let Some(state) = subscriber.state.upgrade() else {
                return false;
            };
            lock_unpoisoned(&state).push(push.clone(), self.queue_limit);
            if let Some(wake) = &subscriber.wake {
                wake();
            }
            true
        });
    }
}

/// Authoritative frame and delta state of one hosted session.
struct SessionAuthority {
    session_id: String,
    generation: u64,
    seq: u64,
    snapshot_seq: u64,
    cols: u16,
    rows: u16,
    current: Option<Arc<Frame>>,
    retained: VecDeque<TerminalDeltaEnvelope>,
    last_meta: Option<(String, Option<String>)>,
}

enum FrameUpdate {
    Unchanged,
    Delta(TerminalDeltaEnvelope),
    Snapshot(TerminalSnapshotEnvelope),
}

#[derive(Debug, PartialEq)]
enum AttachPlan {
    Snapshot {
        snapshot: Option<TerminalFrame>,
        seq: u64,
        generation: u64,
    },
    Resume {
        seq: u64,
        generation: u64,
        deltas: Vec<TerminalDeltaEnvelope>,
    },
}

impl SessionAuthority {
    fn new(id: SessionId, cols: u16, rows: u16, title: String, cwd: Option<String>) -> Self {
        Self {
            session_id: id.to_string(),
            generation: 1,
            seq: 0,
            snapshot_seq: 0,
            cols,
            rows,
            current: None,
            retained: VecDeque::new(),
            last_meta: Some((title, cwd)),
        }
    }

    /// Fold one newly published frame into the authoritative state.
    fn apply_frame(&mut self, frame: Arc<Frame>, retention_limit: usize) -> FrameUpdate {
        self.cols = frame.cols;
        self.rows = frame.rows;
        let previous = self.current.as_ref().map(Arc::clone);
        if let Some(previous) = previous {
            if previous.cols == frame.cols && previous.rows == frame.rows {
                if let Some(delta) = FrameDelta::diff(&previous, &frame) {
                    if !delta.has_changes() {
                        self.current = Some(frame);
                        return FrameUpdate::Unchanged;
                    }
                    let seq = self.seq + 1;
                    let envelope = TerminalDeltaEnvelope {
                        session_id: self.session_id.clone(),
                        generation: self.generation,
                        seq,
                        delta: TerminalFrameDelta::from(delta),
                    };
                    self.seq = seq;
                    self.retained.push_back(envelope.clone());
                    while self.retained.len() > retention_limit {
                        self.retained.pop_front();
                    }
                    self.current = Some(frame);
                    return FrameUpdate::Delta(envelope);
                }
            }
            // A dimension change breaks delta continuity: start a new
            // generation and discard deltas that belong to the old one.
            self.generation += 1;
        }
        self.seq += 1;
        self.snapshot_seq = self.seq;
        self.retained.clear();
        let snapshot = TerminalFrame::from(frame.as_ref());
        self.current = Some(frame);
        FrameUpdate::Snapshot(TerminalSnapshotEnvelope {
            session_id: self.session_id.clone(),
            generation: self.generation,
            seq: self.seq,
            snapshot,
        })
    }

    fn can_resume(&self, last_acked_seq: u64) -> bool {
        if last_acked_seq > self.seq || last_acked_seq < self.snapshot_seq {
            return false;
        }
        if last_acked_seq == self.seq {
            return true;
        }
        self.retained
            .front()
            .is_some_and(|first| first.seq <= last_acked_seq + 1)
    }

    fn attach_plan(&self, last_acked_seq: Option<u64>, generation: Option<u64>) -> AttachPlan {
        if generation == Some(self.generation) && self.current.is_some() {
            if let Some(last_acked_seq) = last_acked_seq {
                if self.can_resume(last_acked_seq) {
                    let deltas = self
                        .retained
                        .iter()
                        .filter(|envelope| envelope.seq > last_acked_seq)
                        .cloned()
                        .collect();
                    return AttachPlan::Resume {
                        seq: self.seq,
                        generation: self.generation,
                        deltas,
                    };
                }
            }
        }
        AttachPlan::Snapshot {
            snapshot: self
                .current
                .as_ref()
                .map(|frame| TerminalFrame::from(frame.as_ref())),
            seq: self.seq,
            generation: self.generation,
        }
    }

    fn ack(&mut self, seq: u64) -> Result<(), SessionHostError> {
        if seq > self.seq {
            return Err(SessionHostError::InvalidParams(format!(
                "acknowledged seq {seq} exceeds current seq {}",
                self.seq
            )));
        }
        while self
            .retained
            .front()
            .is_some_and(|envelope| envelope.seq <= seq)
        {
            self.retained.pop_front();
        }
        Ok(())
    }

    fn snapshot_result(&self) -> Option<TerminalSnapshotResult> {
        self.current.as_ref().map(|frame| TerminalSnapshotResult {
            snapshot: TerminalFrame::from(frame.as_ref()),
            seq: self.seq,
            generation: self.generation,
        })
    }

    fn update_meta(&mut self, title: String, cwd: Option<String>) -> bool {
        let next = (title, cwd);
        if self.last_meta.as_ref() == Some(&next) {
            return false;
        }
        self.last_meta = Some(next);
        true
    }
}

/// Attachment and activity metadata used by `session.list` and the daemon
/// idle-session reaper. Kept separate from the frame state lock so listing
/// sessions never blocks a frame update.
#[derive(Clone, Copy, Debug)]
struct AttachmentState {
    clients: u32,
    created_at: u64,
    last_active_at: u64,
    detached_since: Option<u64>,
}

impl AttachmentState {
    fn new(now_secs: u64) -> Self {
        Self {
            clients: 0,
            created_at: now_secs,
            last_active_at: now_secs,
            detached_since: Some(now_secs),
        }
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// One hosted session: its handle, authoritative frame state and monitors.
struct HostedSession {
    handle: Arc<SessionHandle>,
    broadcast: Arc<SessionBroadcast>,
    /// Authoritative agent-state host notified on metadata and exit changes.
    agents: Arc<AgentHost>,
    retention_limit: usize,
    state: Mutex<SessionAuthority>,
    attachment: Mutex<AttachmentState>,
    frame_ready: Condvar,
    /// Serializes draining/publishing frames so the exit event cannot overtake
    /// the final frame published just before it.
    frame_gate: Mutex<()>,
}

impl HostedSession {
    fn id(&self) -> SessionId {
        self.handle.id()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, SessionAuthority> {
        lock_unpoisoned(&self.state)
    }

    fn spawn_monitors(self: &Arc<Self>, wake: AsyncReceiver<()>) -> std::io::Result<()> {
        let id = self.id();
        let frames = Arc::clone(self);
        let frame_wake = wake.clone();
        thread::Builder::new()
            .name(format!("session-frames-{id}"))
            .spawn(move || {
                loop {
                    let received = frame_wake.recv_blocking();
                    frames.drain_frames();
                    if received.is_err() {
                        break;
                    }
                }
            })?;
        let events = Arc::clone(self);
        let event_wake = wake.clone();
        if let Err(error) = thread::Builder::new()
            .name(format!("session-events-{id}"))
            .spawn(move || events.run_event_monitor(event_wake))
        {
            // Stop the frame monitor through the shared wake channel.
            wake.close();
            return Err(error);
        }
        Ok(())
    }

    /// Take every pending frame from the latest-wins slot and fold it into the
    /// authoritative state, publishing any resulting push.
    fn drain_frames(&self) {
        let _gate = lock_unpoisoned(&self.frame_gate);
        while let Some(frame) = self.handle.frames().take() {
            self.apply_frame(frame);
        }
    }

    fn apply_frame(&self, frame: Arc<Frame>) {
        let update = {
            let mut state = self.lock_state();
            state.apply_frame(frame, self.retention_limit)
        };
        match update {
            FrameUpdate::Unchanged => {}
            FrameUpdate::Delta(envelope) => {
                let push = SessionPush {
                    session_id: envelope.session_id.clone(),
                    seq: envelope.seq,
                    kind: SessionPushKind::Delta(envelope),
                };
                self.broadcast.publish(push);
            }
            FrameUpdate::Snapshot(result) => {
                self.frame_ready.notify_all();
                let push = SessionPush {
                    session_id: result.session_id.clone(),
                    seq: result.seq,
                    kind: SessionPushKind::Snapshot(result),
                };
                self.broadcast.publish(push);
            }
        }
    }

    fn run_event_monitor(&self, wake: AsyncReceiver<()>) {
        loop {
            match block_on(self.handle.events().recv()) {
                Ok(event) => {
                    let exited = matches!(event, SessionEvent::Exited { .. });
                    self.handle_event(event);
                    if exited {
                        wake.close();
                        return;
                    }
                }
                Err(_) => {
                    wake.close();
                    self.drain_frames();
                    return;
                }
            }
        }
    }

    fn handle_event(&self, event: SessionEvent) {
        match event {
            SessionEvent::Exited { code } => {
                // Ensure the final frame published before the exit is queued
                // ahead of the exit notification.
                self.drain_frames();
                self.sync_agent_snapshot();
                self.broadcast_event(SessionEventDto::Exited { code });
            }
            SessionEvent::Error(message) => {
                self.broadcast_event(SessionEventDto::Error { message });
            }
            SessionEvent::Clipboard(text) => {
                self.broadcast_event(SessionEventDto::Clipboard { text });
            }
            SessionEvent::Bell => self.broadcast_event(SessionEventDto::Bell),
            SessionEvent::Meta => self.broadcast_meta_if_changed(),
            SessionEvent::Search => {}
        }
    }

    fn broadcast_meta_if_changed(&self) {
        let meta = self.handle.meta();
        let cwd = self
            .handle
            .current_dir()
            .map(|path| path.display().to_string());
        // Agent state tracks status/task/agent changes that do not alter the
        // terminal title or cwd, so sync unconditionally on every meta wake.
        self.agents.sync_session(self.id(), &meta, cwd.clone());
        let title = meta
            .title
            .clone()
            .unwrap_or_else(|| self.handle.label().to_string());
        let changed = self.lock_state().update_meta(title.clone(), cwd.clone());
        if changed {
            self.broadcast_event(SessionEventDto::Meta { title, cwd });
        }
    }

    /// Push the latest session metadata into the agent snapshot. Called on
    /// exit so the final exit code/running state is recorded even if the meta
    /// wake raced with the exit notification.
    fn sync_agent_snapshot(&self) {
        let meta = self.handle.meta();
        let cwd = self
            .handle
            .current_dir()
            .map(|path| path.display().to_string());
        self.agents.sync_session(self.id(), &meta, cwd);
    }

    fn broadcast_event(&self, event: SessionEventDto) {
        let session_id = self.id().to_string();
        let seq = self.lock_state().seq;
        let envelope = SessionEventEnvelope {
            session_id: session_id.clone(),
            event,
        };
        self.broadcast.publish(SessionPush {
            session_id,
            seq,
            kind: SessionPushKind::Event(envelope),
        });
    }

    fn mark_attached(&self) {
        let mut attachment = lock_unpoisoned(&self.attachment);
        attachment.clients = attachment.clients.saturating_add(1);
        attachment.detached_since = None;
        attachment.last_active_at = unix_now_secs();
    }

    fn mark_detached(&self) {
        let mut attachment = lock_unpoisoned(&self.attachment);
        attachment.clients = attachment.clients.saturating_sub(1);
        let now = unix_now_secs();
        if attachment.clients == 0 {
            attachment.detached_since = Some(now);
        }
        attachment.last_active_at = now;
    }

    fn touch(&self) {
        lock_unpoisoned(&self.attachment).last_active_at = unix_now_secs();
    }

    fn is_idle_detached(&self, now_secs: u64, ttl_secs: u64) -> bool {
        if ttl_secs == 0 {
            return false;
        }
        let attachment = lock_unpoisoned(&self.attachment);
        attachment.clients == 0
            && attachment
                .detached_since
                .is_some_and(|since| now_secs.saturating_sub(since) >= ttl_secs)
    }

    fn info(&self) -> SessionInfo {
        let (cols, rows) = {
            let state = self.lock_state();
            (state.cols, state.rows)
        };
        let attachment = *lock_unpoisoned(&self.attachment);
        let meta = self.handle.meta();
        let label = self.handle.label().to_string();
        SessionInfo {
            session_id: self.handle.id().to_string(),
            label,
            title: meta
                .title
                .clone()
                .unwrap_or_else(|| self.handle.label().to_string()),
            cwd: self
                .handle
                .current_dir()
                .map(|path| path.display().to_string()),
            shell_pid: self.handle.shell_pid(),
            cols,
            rows,
            running: meta.exit_code.is_none() && meta.ended_ms.is_none(),
            exit_code: meta.exit_code,
            created_at: attachment.created_at,
            attached: attachment.clients > 0,
            last_active_at: attachment.last_active_at,
            detached_since: attachment.detached_since,
        }
    }

    fn attach_result(&self, params: &SessionAttachParams) -> SessionAttachResult {
        let plan = self
            .lock_state()
            .attach_plan(params.last_acked_seq, params.generation);
        let session = self.info();
        match plan {
            AttachPlan::Snapshot {
                snapshot,
                seq,
                generation,
            } => SessionAttachResult {
                session,
                mode: SessionAttachMode::Snapshot,
                snapshot,
                seq,
                generation,
                deltas: Vec::new(),
            },
            AttachPlan::Resume {
                seq,
                generation,
                deltas,
            } => SessionAttachResult {
                session,
                mode: SessionAttachMode::Resume,
                snapshot: None,
                seq,
                generation,
                deltas,
            },
        }
    }

    fn wait_for_frame(
        &self,
        timeout: Duration,
    ) -> Result<TerminalSnapshotResult, SessionHostError> {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock_state();
        loop {
            if let Some(result) = state.snapshot_result() {
                return Ok(result);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(SessionHostError::NoFrame(self.id()));
            }
            let (guard, waited) = self
                .frame_ready
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
            if waited.timed_out() && state.snapshot_result().is_none() {
                return Err(SessionHostError::NoFrame(self.id()));
            }
        }
    }
}

/// Block one monitor thread on an async receive without a runtime.
fn block_on<F: Future>(future: F) -> F::Output {
    struct ThreadWaker(thread::Thread);

    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => thread::park(),
        }
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Decode and validate one input payload without writing it, so a failed
/// respond never consumes a pending interaction.
fn validate_session_input(input: &SessionInput) -> Result<(), ProtocolError> {
    match input {
        SessionInput::Bytes { data } | SessionInput::Pointer { data } => {
            decode_input_bytes(data).map(|_| ())
        }
        SessionInput::Text { .. } | SessionInput::Paste { .. } => Ok(()),
    }
}

fn write_session_input(
    hosted: &HostedSession,
    input: &SessionInput,
) -> Result<(), SessionHostError> {
    match input {
        SessionInput::Bytes { data } => {
            let bytes = decode_input_bytes(data)
                .map_err(|error| SessionHostError::InvalidParams(error.message))?;
            hosted.handle.write(bytes);
        }
        SessionInput::Pointer { data } => {
            let bytes = decode_input_bytes(data)
                .map_err(|error| SessionHostError::InvalidParams(error.message))?;
            hosted.handle.write_pointer(bytes);
        }
        SessionInput::Text { text } => hosted.handle.write_text(text.clone()),
        SessionInput::Paste { text } => hosted.handle.paste(text.clone()),
    }
    Ok(())
}

/// Authoritative registry of every local session owned by one server process.
///
/// The host is shared across connection threads. Spawning and terminating a
/// process never happens while the registry lock is held.
pub struct SessionHost {
    sessions: Mutex<HashMap<SessionId, Arc<HostedSession>>>,
    broadcast: Arc<SessionBroadcast>,
    agents: Arc<AgentHost>,
    delta_retention_limit: usize,
}

impl SessionHost {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            broadcast: Arc::new(SessionBroadcast::new(SESSION_PUSH_QUEUE_LIMIT)),
            agents: Arc::new(AgentHost::new()),
            delta_retention_limit: DELTA_RETENTION_LIMIT,
        }
    }

    /// Configure the directory used for per-session agent snapshots before
    /// any session is created. `SessionHost::new` keeps agent state in memory.
    pub fn with_agents_dir(mut self, dir: PathBuf) -> Self {
        self.agents = Arc::new(AgentHost::new().with_state_dir(dir));
        self
    }

    /// The authoritative agent-state host for the sessions in this registry.
    pub fn agents(&self) -> &AgentHost {
        &self.agents
    }

    /// Override the number of terminal deltas retained per session for
    /// `session.attach` resume. A limit of `0` keeps
    /// [`DELTA_RETENTION_LIMIT`].
    pub fn with_delta_retention_limit(mut self, limit: usize) -> Self {
        self.delta_retention_limit = if limit == 0 {
            DELTA_RETENTION_LIMIT
        } else {
            limit
        };
        self
    }

    /// Override the number of session pushes queued per connection before
    /// older pushes are dropped. A limit of `0` keeps
    /// [`SESSION_PUSH_QUEUE_LIMIT`].
    pub fn with_push_queue_limit(mut self, limit: usize) -> Self {
        self.broadcast = Arc::new(SessionBroadcast::new(if limit == 0 {
            SESSION_PUSH_QUEUE_LIMIT
        } else {
            limit
        }));
        self
    }

    /// Spawn a local PTY session and register its handle by session id.
    pub fn create(&self, config: SessionConfig) -> Result<Arc<SessionHandle>, SessionHostError> {
        let hosted = self.spawn_hosted(config)?;
        let handle = Arc::clone(&hosted.handle);
        let id = handle.id();
        let wake = handle.wake().clone();
        if let Err(error) = hosted.spawn_monitors(wake) {
            self.agents.remove_session(id);
            handle.kill();
            return Err(SessionHostError::Spawn(format!(
                "failed to start session monitors: {error}"
            )));
        }
        // Wait briefly for the actor's initial frame so a fresh attach or
        // snapshot sees an authoritative picture. A timeout still registers
        // the session; late frames are folded in by the monitors.
        let _ = hosted.wait_for_frame(INITIAL_FRAME_TIMEOUT);
        self.lock_sessions().insert(id, hosted);
        Ok(handle)
    }

    fn spawn_hosted(&self, config: SessionConfig) -> Result<Arc<HostedSession>, SessionHostError> {
        let cols = config.cols.max(2);
        let rows = config.rows.max(1);
        // Spawn outside the registry lock: process creation can block and the
        // host is shared by every connection thread.
        let handle =
            spawn_local(config).map_err(|error| SessionHostError::Spawn(error.to_string()))?;
        let id = handle.id();
        let handle = Arc::new(handle);
        let meta = handle.meta();
        let title = meta
            .title
            .clone()
            .unwrap_or_else(|| handle.label().to_string());
        let cwd = handle.current_dir().map(|path| path.display().to_string());
        let hosted = Arc::new(HostedSession {
            handle: Arc::clone(&handle),
            broadcast: Arc::clone(&self.broadcast),
            agents: Arc::clone(&self.agents),
            retention_limit: self.delta_retention_limit,
            state: Mutex::new(SessionAuthority::new(id, cols, rows, title, cwd.clone())),
            attachment: Mutex::new(AttachmentState::new(unix_now_secs())),
            frame_ready: Condvar::new(),
            frame_gate: Mutex::new(()),
        });
        // Register before the monitors start so a metadata event emitted
        // while the session spawns is folded into the initial agent snapshot.
        self.agents.register_session(id, &meta, cwd);
        Ok(hosted)
    }

    /// Create a hosted session from `session.create` parameters.
    pub fn create_session(
        &self,
        params: &SessionCreateParams,
    ) -> Result<SessionCreateResult, SessionHostError> {
        self.create_with_control(params, None)
    }

    pub fn create_with_control(
        &self,
        params: &SessionCreateParams,
        control: Option<cob_server_protocol::LocalControl>,
    ) -> Result<SessionCreateResult, SessionHostError> {
        if params.cols == 0 || params.rows == 0 {
            return Err(SessionHostError::InvalidParams(
                "session cols and rows must be greater than zero".to_string(),
            ));
        }
        let mut env = Vec::new();
        if let Some(control) = control {
            if !control.endpoint.ip().is_loopback()
                || control.endpoint.port() == 0
                || !std::path::Path::new(&control.exe).is_absolute()
                || [&control.token, &control.pane_id, &control.exe]
                    .into_iter()
                    .any(|v| v.is_empty() || v.contains('\0') || v.len() > 32767)
            {
                return Err(SessionHostError::InvalidParams(
                    "invalid local control context".into(),
                ));
            }
            env = vec![
                (
                    "COBDECK_CONTROL_ENDPOINT".into(),
                    control.endpoint.to_string(),
                ),
                ("COBDECK_CONTROL_TOKEN".into(), control.token),
                ("COBDECK_PANE_ID".into(), control.pane_id),
                ("COBDECK_EXE".into(), control.exe),
            ];
        }
        let defaults = SessionConfig::default();
        let config = SessionConfig {
            env,
            cwd: params.cwd.as_ref().map(PathBuf::from),
            label: params.label.clone().unwrap_or_default(),
            cols: params.cols,
            rows: params.rows,
            scrollback: params.scrollback.unwrap_or(defaults.scrollback),
            ..defaults
        };
        let handle = self.create(config)?;
        let id = handle.id();
        self.session_info(id)
            .map(|session| SessionCreateResult { session })
            .ok_or(SessionHostError::NotFound(id))
    }

    /// Every registered session, including sessions that exited but were not
    /// closed yet, ordered by ascending session id.
    pub fn list(&self) -> Vec<Arc<SessionHandle>> {
        let mut sessions: Vec<Arc<SessionHandle>> = self
            .lock_sessions()
            .values()
            .map(|hosted| Arc::clone(&hosted.handle))
            .collect();
        sessions.sort_unstable_by_key(|handle| handle.id());
        sessions
    }

    /// Protocol metadata of every registered session in id order.
    pub fn list_sessions(&self) -> SessionListResult {
        let mut hosted: Vec<Arc<HostedSession>> = self.lock_sessions().values().cloned().collect();
        hosted.sort_unstable_by_key(|session| session.id());
        SessionListResult {
            sessions: hosted.iter().map(|session| session.info()).collect(),
        }
    }

    /// Protocol metadata of one registered session.
    pub fn session_info(&self, id: SessionId) -> Option<SessionInfo> {
        self.lock_sessions().get(&id).map(|session| session.info())
    }

    /// Look up one registered session by id.
    pub fn get(&self, id: SessionId) -> Option<Arc<SessionHandle>> {
        self.lock_sessions()
            .get(&id)
            .map(|hosted| Arc::clone(&hosted.handle))
    }

    /// Remove a session from the registry and explicitly kill its process,
    /// even when other holders still own a handle clone. Returns immediately;
    /// callers observe termination through the handle's metadata and events.
    pub fn close(&self, id: SessionId) -> Result<(), SessionHostError> {
        let handle = {
            let mut sessions = self.lock_sessions();
            let hosted = sessions.remove(&id).ok_or(SessionHostError::NotFound(id))?;
            Arc::clone(&hosted.handle)
        };
        self.agents.remove_session(id);
        handle.kill();
        Ok(())
    }

    /// Decide whether an attach resumes from retained deltas or needs a
    /// snapshot, and return the matching attach result.
    pub fn attach(
        &self,
        id: SessionId,
        params: &SessionAttachParams,
    ) -> Result<SessionAttachResult, SessionHostError> {
        let hosted = self.hosted(id)?;
        Ok(hosted.attach_result(params))
    }

    /// Record that a client connection attached to the session. Each
    /// connection calls this at most once per attached session and pairs it
    /// with [`Self::mark_detached`] on detach or connection drop.
    pub fn mark_attached(&self, id: SessionId) -> Result<(), SessionHostError> {
        self.hosted(id)?.mark_attached();
        Ok(())
    }

    /// Record that a client connection detached from the session. A session
    /// with no remaining attachments starts its idle countdown.
    pub fn mark_detached(&self, id: SessionId) {
        if let Ok(hosted) = self.hosted(id) {
            hosted.mark_detached();
        }
    }

    /// Close and kill every detached session that has been idle for at least
    /// `ttl_secs` as of `now_secs`. A `ttl_secs` of `0` disables reaping.
    pub fn reap_idle_detached(&self, now_secs: u64, ttl_secs: u64) -> Vec<SessionId> {
        if ttl_secs == 0 {
            return Vec::new();
        }
        let idle: Vec<SessionId> = {
            let sessions = self.lock_sessions();
            sessions
                .iter()
                .filter_map(|(id, hosted)| {
                    hosted.is_idle_detached(now_secs, ttl_secs).then_some(*id)
                })
                .collect()
        };
        let mut closed = Vec::new();
        for id in idle {
            if self.close(id).is_ok() {
                closed.push(id);
            }
        }
        closed
    }

    /// Current authoritative snapshot. Waits briefly for the actor's initial
    /// frame when the session has not published one yet.
    pub fn snapshot(&self, id: SessionId) -> Result<TerminalSnapshotResult, SessionHostError> {
        let hosted = self.hosted(id)?;
        hosted.wait_for_frame(INITIAL_FRAME_TIMEOUT)
    }

    /// Current authoritative snapshot without waiting, if one exists.
    pub fn try_snapshot(&self, id: SessionId) -> Option<TerminalSnapshotResult> {
        let hosted = self.lock_sessions().get(&id).cloned()?;
        hosted.lock_state().snapshot_result()
    }

    /// Acknowledge deltas up to `seq` and trim them from the retention window.
    pub fn ack(&self, id: SessionId, seq: u64) -> Result<(), SessionHostError> {
        let hosted = self.hosted(id)?;
        let result = hosted.lock_state().ack(seq);
        if result.is_ok() {
            hosted.touch();
        }
        result
    }

    /// Feed one client input into the session's ordered command queue.
    pub fn input(&self, id: SessionId, input: &SessionInput) -> Result<(), SessionHostError> {
        let hosted = self.hosted(id)?;
        write_session_input(&hosted, input)?;
        hosted.touch();
        Ok(())
    }

    /// Resolve one pending agent interaction and feed the reply into the
    /// session's ordered input queue. An unknown session or interaction id
    /// returns `NotFound` and writes nothing; malformed input returns
    /// `InvalidParams` before the pending entry is consumed.
    pub fn respond_agent(
        &self,
        id: SessionId,
        interaction_id: &str,
        input: &SessionInput,
    ) -> Result<AgentSnapshot, ProtocolError> {
        let hosted = self.hosted(id).map_err(ProtocolError::from)?;
        validate_session_input(input)?;
        let snapshot = self
            .agents
            .resolve_pending(id, interaction_id)
            .map_err(ProtocolError::from)?;
        write_session_input(&hosted, input).map_err(ProtocolError::from)?;
        hosted.touch();
        Ok(snapshot)
    }

    /// Acknowledge the session's `finished_unread` latch by sending
    /// `Command::MarkSeen` to the session actor. The actor clears the latch in
    /// its tracker and publishes a metadata update, which the agent host folds
    /// into the snapshot. An unknown session returns `NotFound`.
    pub fn mark_seen(&self, id: SessionId) -> Result<(), SessionHostError> {
        let hosted = self.hosted(id)?;
        hosted.handle.mark_seen();
        Ok(())
    }

    /// Explicitly resize the authoritative terminal grid.
    pub fn resize(&self, id: SessionId, cols: u16, rows: u16) -> Result<(), SessionHostError> {
        if cols == 0 || rows == 0 {
            return Err(SessionHostError::InvalidParams(
                "session cols and rows must be greater than zero".to_string(),
            ));
        }
        let hosted = self.hosted(id)?;
        hosted.handle.resize(cols, rows);
        hosted.touch();
        Ok(())
    }

    pub fn terminal_view(
        &self,
        id: SessionId,
        action: cob_server_protocol::TerminalViewAction,
    ) -> Result<cob_server_protocol::TerminalViewResult, SessionHostError> {
        use cob_server_protocol::{
            TerminalMatch, TerminalViewAction as Action, TerminalViewResult as Reply,
        };
        let hosted = self.hosted(id)?;
        let handle = &hosted.handle;
        match action {
            Action::Scroll { delta } => handle.scroll(delta),
            Action::ScrollTo { offset: 0 } => handle.scroll_to_bottom(),
            Action::ScrollTo { offset } => handle.scroll_to(offset),
            Action::Focus { focused } => handle.focus(focused),
            Action::CellSize { width, height } => handle.set_cell_size(width.max(1), height.max(1)),
            Action::LineTimestamps { enabled } => handle.set_line_timestamps(enabled),
            Action::FrameInterval { millis } => {
                handle.set_frame_interval(Duration::from_millis(millis.clamp(1, 1000)))
            }
            Action::HoldPty { held } => handle.hold_pty(held),
            Action::HoldResize { held } => handle.hold_resize(held),
            Action::Search { query, limit } => {
                let snapshot = handle
                    .query_search(query, limit.min(10_000))
                    .ok_or(SessionHostError::NoFrame(id))?;
                return Ok(Reply::Search {
                    query: snapshot.query,
                    generation: snapshot.generation,
                    matches: snapshot
                        .matches
                        .into_iter()
                        .map(|m| TerminalMatch {
                            line: m.line,
                            start_col: m.start_col,
                            end_line: m.end_line,
                            end_col: m.end_col,
                        })
                        .collect(),
                });
            }
            Action::CopyRange { start, end } => {
                let text = handle
                    .query_range(cob_term_core::GridRange { start, end })
                    .ok_or(SessionHostError::NoFrame(id))?;
                return Ok(Reply::Copy { text });
            }
        }
        Ok(Reply::Applied)
    }

    /// Recolour the authoritative terminal with a plain palette.
    pub fn set_palette(
        &self,
        id: SessionId,
        palette: TerminalPalette,
    ) -> Result<(), SessionHostError> {
        let hosted = self.hosted(id)?;
        hosted.handle.set_palette(palette.into());
        Ok(())
    }

    /// Number of registered sessions.
    pub fn len(&self) -> usize {
        self.lock_sessions().len()
    }

    /// Whether no session is registered.
    pub fn is_empty(&self) -> bool {
        self.lock_sessions().is_empty()
    }

    /// Independent live push stream for one connection.
    pub fn session_stream(&self) -> SessionStream {
        self.broadcast.subscribe(None)
    }

    /// Like [`Self::session_stream`], and also invokes `wake` after pushes are
    /// queued so a transport loop blocked on input can poll promptly.
    pub fn session_stream_with_wake(&self, wake: WakeCallback) -> SessionStream {
        self.broadcast.subscribe(Some(wake))
    }

    fn hosted(&self, id: SessionId) -> Result<Arc<HostedSession>, SessionHostError> {
        self.lock_sessions()
            .get(&id)
            .cloned()
            .ok_or(SessionHostError::NotFound(id))
    }

    fn lock_sessions(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Arc<HostedSession>>> {
        lock_unpoisoned(&self.sessions)
    }
}

impl Default for SessionHost {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SessionHost {
    fn drop(&mut self) {
        let sessions: Vec<Arc<HostedSession>> = {
            let mut registry = self.lock_sessions();
            registry.drain().map(|(_, hosted)| hosted).collect()
        };
        for hosted in sessions {
            hosted.handle.kill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Closes every tracked session when the test ends, including on panic.
    struct Cleanup<'a> {
        host: &'a SessionHost,
        ids: Vec<SessionId>,
    }

    impl<'a> Cleanup<'a> {
        fn new(host: &'a SessionHost) -> Self {
            Self {
                host,
                ids: Vec::new(),
            }
        }

        fn track(&mut self, id: SessionId) -> SessionId {
            self.ids.push(id);
            id
        }
    }

    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            for id in self.ids.drain(..) {
                let _ = self.host.close(id);
            }
        }
    }

    fn config(label: &str, program: &str, args: &[&str]) -> SessionConfig {
        SessionConfig {
            program: Some(program.to_string()),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            label: label.to_string(),
            cols: 80,
            rows: 24,
            ..SessionConfig::default()
        }
    }

    #[cfg(windows)]
    fn short_lived(label: &str) -> SessionConfig {
        config(label, "cmd.exe", &["/c", "exit 7"])
    }

    #[cfg(not(windows))]
    fn short_lived(label: &str) -> SessionConfig {
        config(label, "/bin/sh", &["-c", "exit 7"])
    }

    #[cfg(windows)]
    fn long_lived(label: &str) -> SessionConfig {
        config(label, "cmd.exe", &["/c", "ping -n 30 127.0.0.1 >nul"])
    }

    #[cfg(not(windows))]
    fn long_lived(label: &str) -> SessionConfig {
        config(label, "/bin/sh", &["-c", "sleep 30"])
    }

    /// Interactive local shell that reads input and lets the PTY echo it back.
    #[cfg(windows)]
    fn echo_input(label: &str) -> SessionConfig {
        config(label, "cmd.exe", &[])
    }

    #[cfg(not(windows))]
    fn echo_input(label: &str) -> SessionConfig {
        config(label, "/bin/sh", &[])
    }

    fn frame_text(frame: &TerminalFrame) -> String {
        frame.cells.iter().map(|cell| cell.ch).collect()
    }

    /// Poll `ready` until it holds or `timeout` elapses.
    fn wait_until(timeout: Duration, mut ready: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if ready() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn frame(cols: u16, rows: u16, ch: char, vt_generation: u64) -> Arc<Frame> {
        use cob_term_core::{CellData, FrameData};

        let mut cells = vec![CellData::default(); cols as usize * rows as usize];
        cells[0] = CellData {
            ch,
            ..CellData::default()
        };
        Arc::new(
            FrameData {
                cols,
                rows,
                cells,
                wrapped_rows: vec![false; rows as usize],
                cursor: Default::default(),
                display_offset: 0,
                history_size: 0,
                modes: Default::default(),
                generation: vt_generation,
                hyperlinks: Vec::new(),
                row_timestamps: Vec::new(),
            }
            .into_frame(),
        )
    }

    #[test]
    fn frames_advance_seq_and_dimension_changes_start_a_new_generation() {
        let mut authority = SessionAuthority::new(1, 3, 2, "bash".into(), None);
        assert_eq!(
            authority.attach_plan(None, None),
            AttachPlan::Snapshot {
                snapshot: None,
                seq: 0,
                generation: 1,
            }
        );

        let first = match authority.apply_frame(frame(3, 2, 'a', 5), 4) {
            FrameUpdate::Snapshot(result) => result,
            _ => panic!("first frame must produce a snapshot"),
        };
        assert_eq!(first.seq, 1);
        assert_eq!(first.generation, 1);
        assert_eq!(first.snapshot.generation, 5);
        assert_eq!(first.snapshot.cols, 3);

        let delta = match authority.apply_frame(frame(3, 2, 'b', 6), 4) {
            FrameUpdate::Delta(envelope) => envelope,
            _ => panic!("same-size frame must produce a delta"),
        };
        assert_eq!(delta.session_id, "1");
        assert_eq!(delta.generation, 1);
        assert_eq!(delta.seq, 2);
        assert_eq!(delta.delta.from_generation, 5);
        assert_eq!(delta.delta.to_generation, 6);
        assert_eq!(delta.delta.cells.len(), 1);
        assert_eq!(delta.delta.cells[0].index, 0);
        assert_eq!(authority.retained.len(), 1);

        // A dimension change breaks delta continuity: new generation, fresh
        // snapshot and the old deltas are discarded.
        let resized = match authority.apply_frame(frame(4, 2, 'c', 7), 4) {
            FrameUpdate::Snapshot(result) => result,
            _ => panic!("dimension change must produce a snapshot"),
        };
        assert_eq!(resized.generation, 2);
        assert_eq!(resized.seq, 3);
        assert_eq!(resized.snapshot.cols, 4);
        assert!(authority.retained.is_empty());

        assert_eq!(
            authority.attach_plan(Some(2), Some(1)),
            AttachPlan::Snapshot {
                snapshot: Some(TerminalFrame::from(frame(4, 2, 'c', 7).as_ref())),
                seq: 3,
                generation: 2,
            }
        );
        assert_eq!(
            authority.attach_plan(Some(3), Some(2)),
            AttachPlan::Resume {
                seq: 3,
                generation: 2,
                deltas: Vec::new(),
            }
        );
    }

    #[test]
    fn resume_replays_retained_deltas_and_ack_trims_the_window() {
        let mut authority = SessionAuthority::new(7, 3, 2, "bash".into(), None);
        assert!(matches!(
            authority.apply_frame(frame(3, 2, 'a', 5), 2),
            FrameUpdate::Snapshot(_)
        ));
        for (ch, generation) in [('b', 6), ('c', 7), ('d', 8)] {
            assert!(matches!(
                authority.apply_frame(frame(3, 2, ch, generation), 2),
                FrameUpdate::Delta(_)
            ));
        }
        // Snapshot at seq 1; retained deltas are seq 3 and 4.
        assert_eq!(authority.seq, 4);
        let retained: Vec<u64> = authority.retained.iter().map(|d| d.seq).collect();
        assert_eq!(retained, vec![3, 4]);

        assert_eq!(
            authority.attach_plan(Some(1), Some(1)),
            AttachPlan::Snapshot {
                snapshot: Some(TerminalFrame::from(frame(3, 2, 'd', 8).as_ref())),
                seq: 4,
                generation: 1,
            }
        );
        assert_eq!(
            authority.attach_plan(Some(2), Some(1)),
            AttachPlan::Resume {
                seq: 4,
                generation: 1,
                deltas: authority.retained.iter().cloned().collect(),
            }
        );
        match authority.attach_plan(Some(3), Some(1)) {
            AttachPlan::Resume { seq, deltas, .. } => {
                assert_eq!(seq, 4);
                assert_eq!(deltas.len(), 1);
                assert_eq!(deltas[0].seq, 4);
            }
            other => panic!("expected resume, got {other:?}"),
        }
        assert_eq!(
            authority.attach_plan(Some(4), Some(1)),
            AttachPlan::Resume {
                seq: 4,
                generation: 1,
                deltas: Vec::new(),
            }
        );
        assert!(matches!(
            authority.attach_plan(Some(5), Some(1)),
            AttachPlan::Snapshot { .. }
        ));
        assert!(matches!(
            authority.attach_plan(None, Some(1)),
            AttachPlan::Snapshot { .. }
        ));
        assert!(matches!(
            authority.attach_plan(Some(4), None),
            AttachPlan::Snapshot { .. }
        ));

        authority.ack(3).expect("ack 3");
        assert_eq!(
            authority.retained.iter().map(|d| d.seq).collect::<Vec<_>>(),
            vec![4]
        );
        assert!(matches!(
            authority.attach_plan(Some(2), Some(1)),
            AttachPlan::Snapshot { .. }
        ));
        assert_eq!(
            authority.attach_plan(Some(3), Some(1)),
            AttachPlan::Resume {
                seq: 4,
                generation: 1,
                deltas: authority.retained.iter().cloned().collect(),
            }
        );

        authority.ack(4).expect("ack 4");
        assert!(authority.retained.is_empty());
        assert!(matches!(
            authority.attach_plan(Some(3), Some(1)),
            AttachPlan::Snapshot { .. }
        ));
        assert_eq!(
            authority.attach_plan(Some(4), Some(1)),
            AttachPlan::Resume {
                seq: 4,
                generation: 1,
                deltas: Vec::new(),
            }
        );
        assert_eq!(
            authority.ack(9),
            Err(SessionHostError::InvalidParams(
                "acknowledged seq 9 exceeds current seq 4".to_string()
            ))
        );
    }

    #[test]
    fn unchanged_frames_do_not_advance_seq_and_meta_changes_are_detected() {
        let mut authority = SessionAuthority::new(3, 2, 1, "bash".into(), None);
        let first = frame(2, 1, 'a', 4);
        assert!(matches!(
            authority.apply_frame(first.clone(), 4),
            FrameUpdate::Snapshot(_)
        ));
        assert!(matches!(
            authority.apply_frame(first, 4),
            FrameUpdate::Unchanged
        ));
        assert_eq!(authority.seq, 1);
        assert!(authority.retained.is_empty());

        assert!(!authority.update_meta("bash".into(), None));
        assert!(authority.update_meta("bash".into(), Some("/tmp".into())));
        assert!(!authority.update_meta("bash".into(), Some("/tmp".into())));
        assert!(authority.update_meta("vim".into(), Some("/tmp".into())));
    }

    #[test]
    fn session_host_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<SessionHost>();
    }

    #[test]
    fn monitors_sync_agent_exit_without_an_attached_view() {
        let host = SessionHost::new();
        let handle = host.create(short_lived("unattached")).unwrap();
        let id = handle.id();
        assert!(wait_until(Duration::from_secs(15), || {
            host.agents()
                .snapshot(id)
                .is_ok_and(|s| s.exit_code == Some(7) && !s.running)
        }));
        host.close(id).unwrap();
        assert!(host.agents().snapshot(id).is_err());
        assert!(host.is_empty());
    }

    #[test]
    fn dropping_host_ends_the_actor_with_a_live_handle() {
        let host = SessionHost::new();
        let handle = host.create(long_lived("owned")).unwrap();
        drop(host);
        assert!(wait_until(Duration::from_secs(10), || handle
            .meta()
            .ended_ms
            .is_some()));
    }

    #[test]
    fn create_registers_sessions_with_unique_ids_and_labels() {
        let host = SessionHost::default();
        let mut cleanup = Cleanup::new(&host);
        assert!(host.is_empty());
        assert_eq!(host.len(), 0);

        let first = host.create(long_lived("alpha")).expect("spawn first");
        cleanup.track(first.id());
        let second = host.create(long_lived("beta")).expect("spawn second");
        cleanup.track(second.id());

        assert_ne!(first.id(), second.id());
        assert_eq!(host.len(), 2);
        assert!(!host.is_empty());
        assert_eq!(first.label(), "alpha");
        assert_eq!(first.meta().name, "alpha");
        assert_eq!(second.label(), "beta");
        assert_eq!(second.meta().name, "beta");

        let listed = host.list();
        let ids: Vec<SessionId> = listed.iter().map(|handle| handle.id()).collect();
        assert_eq!(ids, vec![first.id(), second.id()]);
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));

        let found = host.get(first.id()).expect("get first");
        assert_eq!(found.id(), first.id());
        let unknown = second.id().saturating_add(10_000);
        assert!(host.get(unknown).is_none());
        assert_eq!(host.len(), 2);

        host.close(second.id()).expect("close second");
        assert_eq!(host.len(), 1);
        assert!(host.get(second.id()).is_none());
        assert_eq!(host.list()[0].id(), first.id());
    }

    #[test]
    fn short_lived_session_reports_exit_code_while_listed() {
        let host = SessionHost::new();
        let mut cleanup = Cleanup::new(&host);
        let handle = host.create(short_lived("short")).expect("spawn short");
        let id = cleanup.track(handle.id());

        assert!(
            wait_until(Duration::from_secs(15), || handle
                .meta()
                .exit_code
                .is_some()),
            "short-lived session never reported an exit code"
        );
        assert_eq!(handle.meta().exit_code, Some(7));

        // The exited session stays registered until closed so callers can read
        // its exit code.
        let listed = host.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id(), id);
        assert!(host.get(id).is_some());

        host.close(id).expect("close exited session");
        assert!(host.is_empty());
        assert!(host.get(id).is_none());
    }

    #[test]
    fn close_unknown_id_returns_not_found() {
        let host = SessionHost::new();
        let unknown = 9_999_999;
        let error = host.close(unknown).expect_err("unknown id");
        assert_eq!(error, SessionHostError::NotFound(unknown));
        assert!(error.to_string().contains("not found"));
        assert!(host.is_empty());
    }

    #[test]
    fn close_terminates_long_lived_session_despite_external_handle() {
        let host = SessionHost::new();
        let handle = host.create(long_lived("long")).expect("spawn long");
        let id = handle.id();
        // A caller keeps its own handle clone outside the registry.
        let external: Arc<SessionHandle> = Arc::clone(&handle);
        assert!(external.meta().exit_code.is_none());

        host.close(id).expect("close long");
        assert!(host.get(id).is_none());
        assert!(host.list().is_empty());
        assert_eq!(
            host.close(id).expect_err("second close"),
            SessionHostError::NotFound(id)
        );

        // `SessionHandle::kill` ends the actor with no exit code, so the kill
        // is observed through the end timestamp on the retained handle.
        assert!(
            wait_until(Duration::from_secs(10), || external
                .meta()
                .ended_ms
                .is_some()),
            "the external handle never observed the kill"
        );
        assert!(
            external.meta().exit_code.is_none(),
            "a killed session reports no exit code"
        );
    }

    #[test]
    fn core_exposes_session_host() {
        let core = crate::Core::new();
        let host = core.sessions();
        assert!(host.is_empty());
        let mut cleanup = Cleanup::new(host);
        let handle = host.create(long_lived("core")).expect("spawn via core");
        cleanup.track(handle.id());

        let listed = host.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id(), handle.id());
        assert_eq!(listed[0].meta().name, "core");

        host.close(handle.id()).expect("close via core");
        assert!(host.is_empty());
    }

    #[test]
    fn hosted_session_publishes_snapshot_deltas_and_events_on_its_stream() {
        let host = SessionHost::new();
        let mut cleanup = Cleanup::new(&host);
        let wake_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&wake_count);
        let stream = host.session_stream_with_wake(Arc::new(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        let handle = host.create(long_lived("pushed")).expect("spawn pushed");
        let id = cleanup.track(handle.id());

        let mut pushes = Vec::new();
        assert!(
            wait_until(Duration::from_secs(10), || {
                let drain = stream.drain();
                pushes.extend(drain.pushes);
                pushes.iter().any(|push| {
                    matches!(&push.kind, SessionPushKind::Snapshot(result) if result.seq >= 1)
                })
            }),
            "initial snapshot push never arrived"
        );
        let snapshot = pushes
            .iter()
            .find_map(|push| match &push.kind {
                SessionPushKind::Snapshot(result) => Some(result.clone()),
                _ => None,
            })
            .expect("snapshot push");
        assert_eq!(snapshot.session_id, id.to_string());
        assert_eq!(snapshot.generation, 1);
        assert_eq!(snapshot.snapshot.cols, 80);
        assert!(wake_count.load(std::sync::atomic::Ordering::SeqCst) > 0);

        let attached = host
            .attach(
                id,
                &SessionAttachParams {
                    session_id: id.to_string(),
                    last_acked_seq: Some(snapshot.seq),
                    generation: Some(snapshot.generation),
                },
            )
            .expect("attach");
        assert_eq!(attached.mode, SessionAttachMode::Resume);

        host.resize(id, 90, 30).expect("resize");
        assert!(
            wait_until(Duration::from_secs(10), || {
                let drain = stream.drain();
                pushes.extend(drain.pushes);
                pushes.iter().any(|push| {
                    matches!(&push.kind, SessionPushKind::Snapshot(result) if result.generation == 2 && result.snapshot.cols == 90)
                })
            }),
            "resize never pushed a new generation snapshot"
        );
        let current = host.snapshot(id).expect("snapshot after resize");
        assert_eq!(current.generation, 2);
        assert_eq!(current.snapshot.cols, 90);
        assert_eq!(current.snapshot.rows, 30);

        let listed = host.list_sessions();
        let info = listed
            .sessions
            .iter()
            .find(|info| info.session_id == id.to_string())
            .expect("listed session");
        assert_eq!(info.cols, 90);
        assert_eq!(info.rows, 30);
        assert_eq!(info.label, "pushed");
    }

    #[test]
    fn exit_event_is_pushed_after_the_final_frame() {
        let host = SessionHost::new();
        let mut cleanup = Cleanup::new(&host);
        let stream = host.session_stream();
        let handle = host.create(short_lived("exit")).expect("spawn exit");
        let id = cleanup.track(handle.id());

        let mut pushes = Vec::new();
        let mut saw_exited = false;
        assert!(
            wait_until(Duration::from_secs(15), || {
                let drain = stream.drain();
                pushes.extend(drain.pushes);
                saw_exited = pushes.iter().any(|push| {
                    matches!(
                        &push.kind,
                        SessionPushKind::Event(envelope)
                            if envelope.session_id == id.to_string()
                                && matches!(envelope.event, SessionEventDto::Exited { .. })
                    )
                });
                saw_exited
            }),
            "session exit event never arrived"
        );
        // The authoritative state still serves the final snapshot after exit.
        let snapshot = host.snapshot(id).expect("snapshot after exit");
        assert_eq!(snapshot.generation, 1);
        assert!(snapshot.seq >= 1);
        assert!(host.get(id).is_some());
    }

    #[test]
    fn session_host_registers_agent_state_and_close_removes_it() {
        let host = SessionHost::new();
        let mut cleanup = Cleanup::new(&host);
        let handle = host.create(long_lived("agent-wire")).expect("spawn");
        let id = cleanup.track(handle.id());

        let snapshot = host.agents().snapshot(id).expect("agent snapshot");
        assert_eq!(snapshot.session_id, id.to_string());
        assert!(snapshot.seq >= 1);
        assert!(snapshot.agent.is_none());
        assert!(snapshot.running);
        assert!(snapshot.pending.is_empty());

        // An unknown interaction resolves nothing and reports not_found.
        let error = host
            .respond_agent(id, "missing", &SessionInput::text("x"))
            .expect_err("unknown interaction");
        assert_eq!(error.code, ErrorCode::NotFound);
        assert!(host.agents().snapshot(id).unwrap().pending.is_empty());

        host.close(id).expect("close");
        assert!(matches!(
            host.agents().snapshot(id),
            Err(crate::AgentHostError::NotFound(_))
        ));
    }

    #[test]
    fn mark_seen_accepts_registered_sessions_and_rejects_unknown_ids() {
        let host = SessionHost::new();
        let mut cleanup = Cleanup::new(&host);
        let unknown = 9_999_999;
        assert_eq!(
            host.mark_seen(unknown),
            Err(SessionHostError::NotFound(unknown))
        );

        let handle = host.create(long_lived("mark-seen")).expect("spawn");
        let id = cleanup.track(handle.id());
        host.mark_seen(id).expect("mark seen on registered session");

        host.close(id).expect("close");
        assert_eq!(host.mark_seen(id), Err(SessionHostError::NotFound(id)));
    }

    #[test]
    fn respond_agent_writes_reply_to_pty_and_rejects_unknown_ids() {
        use cob_agent::{AgentRef, Kind, PendingInteraction as CanonicalPending, SessionStatus};

        let host = SessionHost::new();
        let mut cleanup = Cleanup::new(&host);
        let agent_stream = host.agents().agent_stream();
        let handle = host
            .create(echo_input("respond-agent"))
            .expect("spawn shell");
        let id = cleanup.track(handle.id());

        // Let the shell prompt arrive and its status settle so no actor
        // metadata wake races the injected canonical pending state.
        assert!(
            wait_until(Duration::from_secs(15), || {
                let meta = handle.meta();
                meta.bytes_out > 0 && meta.status == SessionStatus::Thinking
            }),
            "shell status never settled before canonical pending injection"
        );
        let _ = agent_stream.drain();

        let mut meta = (*handle.meta()).clone();
        meta.status = SessionStatus::Blocked;
        meta.agent = Some(AgentRef::new("claude", "Claude Code", "claude", "#d97757"));
        meta.pending_interactions = vec![
            CanonicalPending {
                id: "root".to_string(),
                kind: Some(Kind::Permission),
                progress: None,
                app: Some("claude".to_string()),
                title: None,
                msg: Some("Allow edit?".to_string()),
            },
            CanonicalPending {
                id: String::new(),
                kind: None,
                progress: None,
                app: Some("claude".to_string()),
                title: Some("Waiting".to_string()),
                msg: None,
            },
        ];
        let cwd = handle.current_dir().map(|path| path.display().to_string());
        let before_inject = host.agents().snapshot(id).expect("agent snapshot");
        host.agents().sync_session(id, &meta, cwd);
        let injected = host.agents().snapshot(id).expect("agent snapshot");
        assert_eq!(injected.seq, before_inject.seq + 1);
        assert_eq!(
            injected
                .pending
                .iter()
                .map(|pending| pending.id.as_str())
                .collect::<Vec<_>>(),
            vec!["root", ""]
        );
        assert_eq!(injected.pending[0].kind, "permission");
        assert_eq!(injected.pending[0].prompt, "Allow edit?");
        assert_eq!(injected.pending[0].created_seq, injected.seq);
        assert_eq!(injected.pending[1].kind, "blocked");
        assert_eq!(injected.pending[1].prompt, "Waiting");
        assert_eq!(injected.pending[1].created_seq, injected.seq);
        assert!(
            agent_stream
                .drain()
                .pushes
                .iter()
                .any(|push| push.seq == injected.seq && push.snapshot == injected),
            "canonical reconciliation did not publish agent.changed"
        );

        // Unknown interaction ids report NotFound and write no bytes.
        let last_input_before = handle.meta().last_input_ms;
        let unknown_token = format!("T41UNKNOWN{}TOKEN", id);
        let error = host
            .respond_agent(
                id,
                "missing",
                &SessionInput::text(format!("{unknown_token}\r")),
            )
            .expect_err("unknown interaction");
        assert_eq!(error.code, ErrorCode::NotFound);
        assert_eq!(handle.meta().last_input_ms, last_input_before);
        let snapshot = host.snapshot(id).expect("terminal snapshot");
        assert!(!frame_text(&snapshot.snapshot).contains(&unknown_token));
        assert_eq!(
            host.agents().snapshot(id).expect("agent snapshot"),
            injected
        );

        // Respond resolves the canonical entry and the reply bytes reach the
        // real PTY: the terminal echoes the unique token back into its frame.
        let reply_token = format!("T41REPLY{}TOKEN", id);
        let replied = host
            .respond_agent(id, "root", &SessionInput::text(format!("{reply_token}\r")))
            .expect("respond");
        assert_eq!(replied.seq, injected.seq + 1);
        assert_eq!(
            replied
                .pending
                .iter()
                .map(|pending| pending.id.as_str())
                .collect::<Vec<_>>(),
            vec![""]
        );
        assert_eq!(replied.pending[0].created_seq, injected.seq);
        assert!(
            wait_until(Duration::from_secs(15), || {
                host.snapshot(id)
                    .map(|result| frame_text(&result.snapshot).contains(&reply_token))
                    .unwrap_or(false)
            }),
            "the PTY never echoed the respond reply token"
        );
        assert!(
            wait_until(Duration::from_secs(10), || {
                handle.meta().last_input_ms.is_some()
            }),
            "the actor never recorded the respond input"
        );
        let last_input_after = handle.meta().last_input_ms;
        assert_ne!(last_input_after, last_input_before);

        // Retract the remaining canonical entry deterministically instead of
        // waiting for the session-events monitor to observe a metadata wake.
        let mut plain_meta = (*handle.meta()).clone();
        plain_meta.pending_interactions.clear();
        let cwd = handle.current_dir().map(|path| path.display().to_string());
        host.agents().sync_session(id, &plain_meta, cwd);
        let retracted = host.agents().snapshot(id).expect("agent snapshot");
        assert!(
            retracted.pending.is_empty(),
            "metadata without pending interactions must retract canonical entries"
        );
        assert!(retracted.seq > replied.seq);

        // The already resolved `root` id and the metadata-retracted `""` id
        // are both NotFound and leave `last_input_ms` and the terminal
        // untouched.
        let repeat_token = format!("T41REPEAT{}TOKEN", id);
        let error = host
            .respond_agent(id, "root", &SessionInput::text(format!("{repeat_token}\r")))
            .expect_err("repeated interaction");
        assert_eq!(error.code, ErrorCode::NotFound);
        assert_eq!(handle.meta().last_input_ms, last_input_after);
        let snapshot = host.snapshot(id).expect("terminal snapshot");
        assert!(!frame_text(&snapshot.snapshot).contains(&repeat_token));
        let retracted_token = format!("T41EVICTED{}TOKEN", id);
        let error = host
            .respond_agent(id, "", &SessionInput::text(format!("{retracted_token}\r")))
            .expect_err("retracted interaction");
        assert_eq!(error.code, ErrorCode::NotFound);
        assert_eq!(handle.meta().last_input_ms, last_input_after);
        let snapshot = host.snapshot(id).expect("terminal snapshot");
        assert!(!frame_text(&snapshot.snapshot).contains(&retracted_token));
    }

    #[test]
    fn core_agents_dir_persists_session_snapshots_and_cleanup_removes_them() {
        let temp = tempfile::tempdir().unwrap();
        let core = crate::Core::new().with_agents_dir(temp.path().to_path_buf());
        let host = core.sessions();
        let mut cleanup = Cleanup::new(host);
        let handle = host.create(long_lived("agent-persist")).expect("spawn");
        let id = cleanup.track(handle.id());

        let path = temp.path().join(format!("{id}.json"));
        let written: cob_server_protocol::AgentSnapshot =
            serde_json::from_slice(&std::fs::read(&path).expect("persisted snapshot")).unwrap();
        assert_eq!(written.session_id, id.to_string());
        assert!(written.seq >= 1);

        host.close(id).expect("close");
        assert!(!path.exists(), "closed session snapshot must be removed");
    }

    #[test]
    fn push_stream_reports_lagged_sessions_when_the_queue_overflows() {
        let host = SessionHost::new().with_push_queue_limit(2);
        let stream = host.session_stream();
        let push = |seq: u64, session: &str| SessionPush {
            session_id: session.to_string(),
            seq,
            kind: SessionPushKind::Event(SessionEventEnvelope {
                session_id: session.to_string(),
                event: SessionEventDto::Bell,
            }),
        };
        host.broadcast.publish(push(1, "1"));
        host.broadcast.publish(push(2, "2"));
        host.broadcast.publish(push(3, "1"));
        let drain = stream.drain();
        assert_eq!(
            drain.pushes.iter().map(|p| p.seq).collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert_eq!(drain.lagged, vec!["1".to_string()]);
        assert_eq!(drain.pushes[0].topic(), TOPIC_SESSION_EVENT);
        assert!(drain.pushes[0].payload().is_ok());
        let drain = stream.drain();
        assert!(drain.pushes.is_empty());
        assert!(drain.lagged.is_empty());
    }

    #[test]
    fn attachment_state_and_idle_reaper_track_detached_sessions() {
        let host = SessionHost::default();
        let mut cleanup = Cleanup::new(&host);
        let first = host.create(long_lived("attached")).expect("spawn first");
        let first_id = cleanup.track(first.id());
        let second = host.create(long_lived("detached")).expect("spawn second");
        let second_id = cleanup.track(second.id());

        let listed = host.list_sessions().sessions;
        let info = |id: SessionId| {
            listed
                .iter()
                .find(|session| session.session_id == id.to_string())
                .cloned()
                .expect("listed session")
        };
        assert!(!info(first_id).attached);
        assert!(info(first_id).detached_since.is_some());
        assert!(!info(second_id).attached);

        host.mark_attached(first_id).expect("mark attached first");
        host.mark_attached(second_id).expect("mark attached second");
        let listed = host.list_sessions().sessions;
        for id in [first_id, second_id] {
            let session = listed
                .iter()
                .find(|session| session.session_id == id.to_string())
                .expect("listed session");
            assert!(session.attached);
            assert!(session.detached_since.is_none());
            assert!(session.created_at > 0);
            assert!(session.last_active_at > 0);
        }

        host.mark_detached(first_id);
        let listed = host.list_sessions().sessions;
        let first_info = listed
            .iter()
            .find(|session| session.session_id == first_id.to_string())
            .expect("first listed");
        assert!(!first_info.attached);
        assert!(first_info.detached_since.is_some());

        let future = unix_now_secs().saturating_add(3_600);
        assert!(host.reap_idle_detached(future, 0).is_empty());
        assert_eq!(host.reap_idle_detached(future, 60), vec![first_id]);
        assert!(host.get(first_id).is_none());
        assert!(host.get(second_id).is_some());
    }
}
