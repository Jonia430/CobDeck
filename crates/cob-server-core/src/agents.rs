//! Authoritative per-session agent state host.
//!
//! [`AgentHost`] normalizes the existing session metadata into one
//! [`AgentSnapshot`] per hosted session: mapped status, identified agent (if
//! any), title/task/cwd/exit code, the `finished_unread` latch, a per-session
//! monotonic `seq`, the pending interactive prompt queue and the canonical
//! program status records. It does not keep a second status tracker or a
//! terminal: every update is derived from the session handle's
//! `SessionMeta`/`current_dir()` through [`cob_agent::SessionStatus`].
//!
//! # Lifecycle
//!
//! `SessionHost` registers a session when it is created, calls
//! [`AgentHost::sync_session`] when the session actor reports metadata changes
//! or exits, and calls [`AgentHost::remove_session`] when the session closes.
//! Every snapshot change bumps the session's `seq` and is published to live
//! [`AgentStream`]s as an [`AgentChangedEnvelope`]; [`AgentHost::snapshot`]
//! always returns the complete current state so a reconnecting client can
//! resync without replaying the stream.
//!
//! # Pending interactions
//!
//! Canonical blocked records parsed from OSC 7501 by the agent tracker arrive
//! as `SessionMeta::pending_interactions` and are reconciled into the pending
//! queue on [`AgentHost::register_session`] and [`AgentHost::sync_session`].
//! [`AgentHost::report_pending`] (`agent.changed` producers outside metadata)
//! and [`AgentHost::clear_pending`] remain available for manual entries, and
//! metadata reconciliation never retracts a manually reported entry.
//! `agent.respond` resolves an entry with [`AgentHost::resolve_pending`] and
//! writes the reply through `SessionHost::input`; an unknown or repeated id
//! resolves nothing and writes no input.
//!
//! # Persistence
//!
//! With a state directory ([`AgentHost::with_state_dir`]) every snapshot,
//! including its pending queue, is atomically written to
//! `<state_dir>/<session_id>.json` and removed when the session closes. Stale
//! files from a previous process are never read back as live sessions: the
//! server does not promise to restore running agents across a restart.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use cob_agent::{AgentRef, ProgramState, SessionMeta, SessionStatus};
use cob_persist::write_atomic;
use cob_server_protocol::{
    AgentChangedEnvelope, AgentIdentity, AgentListResult, AgentSnapshot, AgentStatusDto, ErrorCode,
    PendingInteraction, ProgramStateDto, ProgramStatusRecord, ProtocolError,
};
use cob_session::SessionId;
use log::warn;

/// Maximum number of agent snapshot pushes queued for one connection before
/// older pushes are dropped and the connection is told the session lagged.
pub const AGENT_PUSH_QUEUE_LIMIT: usize = 256;

/// Failure while addressing or resolving agent state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentHostError {
    /// No live snapshot exists for this session id.
    NotFound(SessionId),
    /// The session exists but has no pending interaction with this id.
    InteractionNotFound {
        session_id: SessionId,
        interaction_id: String,
    },
}

impl fmt::Display for AgentHostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "session not found: {id}"),
            Self::InteractionNotFound {
                session_id,
                interaction_id,
            } => write!(
                f,
                "interaction not found: {interaction_id} (session {session_id})"
            ),
        }
    }
}

impl std::error::Error for AgentHostError {}

impl From<AgentHostError> for ProtocolError {
    fn from(error: AgentHostError) -> Self {
        match error {
            AgentHostError::NotFound(id) => {
                ProtocolError::new(ErrorCode::NotFound, format!("session not found: {id}"))
            }
            AgentHostError::InteractionNotFound {
                session_id,
                interaction_id,
            } => ProtocolError::new(
                ErrorCode::NotFound,
                format!("interaction not found: {interaction_id} (session {session_id})"),
            ),
        }
    }
}

/// Result of draining one connection's live agent push stream.
#[derive(Debug, Default)]
pub struct AgentPushDrain {
    /// Queued snapshot changes in publication order.
    pub pushes: Vec<AgentChangedEnvelope>,
    /// Session ids whose queued pushes were dropped because the stream filled;
    /// consumers resync those sessions from `agent.snapshot`.
    pub lagged: Vec<String>,
}

/// Live agent push stream for one connection.
pub struct AgentStream {
    state: Arc<Mutex<AgentStreamState>>,
}

impl AgentStream {
    /// Remove and return queued snapshot changes plus sessions that lost pushes.
    pub fn drain(&self) -> AgentPushDrain {
        let mut state = lock_unpoisoned(&self.state);
        let pushes = state.queue.drain(..).collect();
        let lagged = std::mem::take(&mut state.dropped).into_iter().collect();
        AgentPushDrain { pushes, lagged }
    }
}

#[derive(Default)]
struct AgentStreamState {
    queue: VecDeque<AgentChangedEnvelope>,
    dropped: BTreeSet<String>,
}

impl AgentStreamState {
    fn push(&mut self, envelope: AgentChangedEnvelope, limit: usize) {
        if self.queue.len() >= limit.max(1) {
            if let Some(dropped) = self.queue.pop_front() {
                self.dropped.insert(dropped.session_id);
            }
        }
        self.queue.push_back(envelope);
    }
}

type WakeCallback = Arc<dyn Fn() + Send + Sync>;

struct AgentSubscriber {
    state: Weak<Mutex<AgentStreamState>>,
    wake: Option<WakeCallback>,
}

struct AgentBroadcast {
    subscribers: Mutex<Vec<AgentSubscriber>>,
    queue_limit: usize,
}

impl AgentBroadcast {
    fn new(queue_limit: usize) -> Self {
        Self {
            subscribers: Mutex::new(Vec::new()),
            queue_limit,
        }
    }

    fn subscribe(&self, wake: Option<WakeCallback>) -> AgentStream {
        let state = Arc::new(Mutex::new(AgentStreamState::default()));
        let mut subscribers = lock_unpoisoned(&self.subscribers);
        subscribers.retain(|subscriber| subscriber.state.strong_count() > 0);
        subscribers.push(AgentSubscriber {
            state: Arc::downgrade(&state),
            wake,
        });
        AgentStream { state }
    }

    fn publish(&self, envelope: AgentChangedEnvelope) {
        let mut subscribers = lock_unpoisoned(&self.subscribers);
        subscribers.retain(|subscriber| {
            let Some(state) = subscriber.state.upgrade() else {
                return false;
            };
            lock_unpoisoned(&state).push(envelope.clone(), self.queue_limit);
            if let Some(wake) = &subscriber.wake {
                wake();
            }
            true
        });
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn status_dto(status: SessionStatus) -> AgentStatusDto {
    match status {
        SessionStatus::Starting => AgentStatusDto::Starting,
        SessionStatus::Unknown => AgentStatusDto::Unknown,
        SessionStatus::Working => AgentStatusDto::Working,
        SessionStatus::Thinking => AgentStatusDto::Thinking,
        SessionStatus::Waiting => AgentStatusDto::Waiting,
        SessionStatus::Blocked => AgentStatusDto::Blocked,
        SessionStatus::Idle => AgentStatusDto::Idle,
        SessionStatus::Exited => AgentStatusDto::Exited,
        SessionStatus::Error => AgentStatusDto::Error,
    }
}

fn identity_from(agent: &AgentRef) -> AgentIdentity {
    AgentIdentity {
        id: agent.id.clone(),
        name: Some(agent.name.clone()),
        version: agent.version.clone(),
    }
}

fn program_state_dto(state: ProgramState) -> ProgramStateDto {
    match state {
        ProgramState::Idle => ProgramStateDto::Idle,
        ProgramState::Working => ProgramStateDto::Working,
        ProgramState::Done => ProgramStateDto::Done,
        ProgramState::Blocked => ProgramStateDto::Blocked,
        ProgramState::Error => ProgramStateDto::Error,
    }
}

/// Map canonical OSC 7501 records in first-reported order, preserving the root
/// record's empty id and the optional fields verbatim.
fn program_status_records(meta: &SessionMeta) -> Vec<ProgramStatusRecord> {
    meta.program_status
        .iter()
        .map(|record| ProgramStatusRecord {
            id: record.id.clone(),
            state: program_state_dto(record.record.state),
            kind: record.record.kind.map(|kind| kind.label().to_string()),
            progress: record.record.progress,
            app: record.record.app.clone(),
            title: record.record.title.clone(),
            msg: record.record.msg.clone(),
        })
        .collect()
}

/// Normalize `SessionMeta` plus the live cwd into one snapshot. `agent` is
/// `None` for an unknown or non-agent session, keeping the terminal
/// projection while still exposing the status from the session metadata.
fn snapshot_from_meta(
    session_id: SessionId,
    seq: u64,
    meta: &SessionMeta,
    cwd: Option<String>,
    pending: Vec<PendingInteraction>,
) -> AgentSnapshot {
    AgentSnapshot {
        session_id: session_id.to_string(),
        seq,
        status: status_dto(meta.status),
        agent: meta.agent.as_ref().map(identity_from),
        title: meta.title.clone().or_else(|| Some(meta.name.clone())),
        task: meta.task.clone(),
        cwd,
        exit_code: meta.exit_code,
        running: meta.exit_code.is_none() && meta.ended_ms.is_none(),
        finished_unread: meta.finished_unread,
        pending,
        program_status: program_status_records(meta),
    }
}

fn snapshot_path(dir: &Path, session_id: SessionId) -> PathBuf {
    dir.join(format!("{session_id}.json"))
}

/// Stable kind label for a canonical blocked record that omitted `kinds`.
const CANONICAL_KIND_FALLBACK: &str = "blocked";

/// Where one queued pending interaction came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingSource {
    /// Derived from `SessionMeta::pending_interactions` (canonical OSC 7501
    /// blocked records); metadata reconciliation may update or retract it.
    Canonical,
    /// Reported through [`AgentHost::report_pending`]; metadata reconciliation
    /// leaves it alone.
    Manual,
}

/// Map one canonical blocked record onto the protocol pending DTO. `created_seq`
/// is assigned by the reconciliation step once the snapshot sequence is known.
fn canonical_interaction(interaction: &cob_agent::PendingInteraction) -> PendingInteraction {
    PendingInteraction {
        id: interaction.id.clone(),
        kind: interaction
            .kind
            .map(|kind| kind.label().to_string())
            .unwrap_or_else(|| CANONICAL_KIND_FALLBACK.to_string()),
        // Prefer the message, fall back to the title, then the empty string so
        // the prompt is always deterministic.
        prompt: interaction
            .msg
            .clone()
            .or_else(|| interaction.title.clone())
            .unwrap_or_default(),
        created_seq: 0,
    }
}

/// Canonical blocked records in metadata order with duplicate ids collapsed to
/// their first occurrence, so one id never enters the queue twice.
fn canonical_interactions(meta: &SessionMeta) -> Vec<PendingInteraction> {
    let mut seen = HashSet::new();
    let mut mapped = Vec::with_capacity(meta.pending_interactions.len());
    for interaction in &meta.pending_interactions {
        if !seen.insert(interaction.id.as_str()) {
            continue;
        }
        mapped.push(canonical_interaction(interaction));
    }
    mapped
}

/// One session's snapshot plus the provenance needed to reconcile canonical
/// pending entries without disturbing manually reported ones.
struct AgentSessionState {
    snapshot: AgentSnapshot,
    sources: HashMap<String, PendingSource>,
    /// Canonical entries resolved or cleared on the server side. An unchanged
    /// canonical record with the same id and `(kind, prompt)` must not re-enter
    /// the queue until it leaves metadata or reports different content.
    suppressed: HashMap<String, (String, String)>,
}

impl AgentSessionState {
    fn new(snapshot: AgentSnapshot) -> Self {
        let sources = snapshot
            .pending
            .iter()
            .map(|pending| (pending.id.clone(), PendingSource::Canonical))
            .collect();
        Self {
            snapshot,
            sources,
            suppressed: HashMap::new(),
        }
    }

    /// Reconcile `SessionMeta::pending_interactions` into the queue.
    ///
    /// Existing canonical entries keep their queue position and `created_seq`
    /// and update changed kind/prompt in place; new ids append at the end in
    /// metadata order with `created_seq = next_seq`; canonical entries missing
    /// from metadata are retracted. Manual entries own their ids: a canonical
    /// record with a manually reported id is ignored, and metadata never
    /// retracts manual entries. Resolving or clearing a canonical entry
    /// suppresses that exact `(id, kind, prompt)` until metadata drops or
    /// changes it.
    fn reconcile_canonical(&mut self, canonical: &[PendingInteraction], next_seq: u64) {
        let AgentSessionState {
            snapshot,
            sources,
            suppressed,
        } = self;
        let canonical_ids: HashSet<&str> = canonical.iter().map(|item| item.id.as_str()).collect();

        snapshot.pending.retain(|pending| {
            !(sources.get(&pending.id) == Some(&PendingSource::Canonical)
                && !canonical_ids.contains(pending.id.as_str()))
        });
        sources.retain(|id, source| {
            *source != PendingSource::Canonical || canonical_ids.contains(id.as_str())
        });
        suppressed.retain(|id, _| canonical_ids.contains(id.as_str()));

        for item in canonical {
            let signature = (item.kind.clone(), item.prompt.clone());
            if let Some(previous) = suppressed.get(&item.id) {
                if *previous == signature {
                    continue;
                }
                suppressed.remove(&item.id);
            }
            if sources.get(&item.id) == Some(&PendingSource::Manual) {
                continue;
            }
            if let Some(existing) = snapshot
                .pending
                .iter_mut()
                .find(|pending| pending.id == item.id)
            {
                existing.kind = item.kind.clone();
                existing.prompt = item.prompt.clone();
                sources.insert(item.id.clone(), PendingSource::Canonical);
            } else {
                let mut entry = item.clone();
                entry.created_seq = next_seq;
                sources.insert(item.id.clone(), PendingSource::Canonical);
                snapshot.pending.push(entry);
            }
        }
    }
}

/// Authoritative agent-state registry shared by every connection thread.
pub struct AgentHost {
    sessions: Mutex<HashMap<SessionId, AgentSessionState>>,
    broadcast: Arc<AgentBroadcast>,
    state_dir: Option<PathBuf>,
}

impl AgentHost {
    /// Create an in-memory host with no disk persistence (`Core::new()` keeps
    /// this default; tests and callers opt into disk with
    /// [`Self::with_state_dir`]).
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            broadcast: Arc::new(AgentBroadcast::new(AGENT_PUSH_QUEUE_LIMIT)),
            state_dir: None,
        }
    }

    /// Persist every snapshot to `<dir>/<session_id>.json` atomically and
    /// delete the file when the session closes. Existing files are never read
    /// on startup: they are stale records from a previous process and are
    /// overwritten or removed as new sessions are registered and closed.
    pub fn with_state_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.state_dir = Some(dir.into());
        self
    }

    /// Override the number of agent pushes queued per connection before older
    /// pushes are dropped. A limit of `0` keeps [`AGENT_PUSH_QUEUE_LIMIT`].
    pub fn with_push_queue_limit(mut self, limit: usize) -> Self {
        self.broadcast = Arc::new(AgentBroadcast::new(if limit == 0 {
            AGENT_PUSH_QUEUE_LIMIT
        } else {
            limit
        }));
        self
    }

    /// Register a newly created session with its initial snapshot (`seq = 1`)
    /// and publish it. Canonical blocked records already present in `meta` enter
    /// the pending queue with `created_seq = 1`. Re-registering the same id
    /// starts over.
    pub fn register_session(&self, session_id: SessionId, meta: &SessionMeta, cwd: Option<String>) {
        let pending = canonical_interactions(meta)
            .into_iter()
            .map(|mut entry| {
                entry.created_seq = 1;
                entry
            })
            .collect();
        let snapshot = snapshot_from_meta(session_id, 1, meta, cwd, pending);
        let mut sessions = lock_unpoisoned(&self.sessions);
        sessions.insert(session_id, AgentSessionState::new(snapshot.clone()));
        self.persist(session_id, &snapshot);
        self.publish(&snapshot);
    }

    /// Fold one metadata update into the session snapshot, reconciling
    /// `meta.pending_interactions` into the pending queue. Unchanged state is a
    /// no-op (no `seq` bump, persistence or publish); any observable change of
    /// status, title, task, agent, exit code, cwd, `finished_unread`, pending
    /// state or program status records advances `seq` once, persists once and
    /// publishes one complete snapshot. Unknown sessions (for example a late
    /// monitor event after close) are ignored.
    pub fn sync_session(&self, session_id: SessionId, meta: &SessionMeta, cwd: Option<String>) {
        let mut sessions = lock_unpoisoned(&self.sessions);
        let Some(state) = sessions.get_mut(&session_id) else {
            return;
        };
        let existing = state.snapshot.clone();
        let next_seq = existing.seq + 1;
        let canonical = canonical_interactions(meta);
        state.reconcile_canonical(&canonical, next_seq);
        let mut next = snapshot_from_meta(
            session_id,
            existing.seq,
            meta,
            cwd,
            state.snapshot.pending.clone(),
        );
        if next == existing {
            return;
        }
        next.seq = next_seq;
        state.snapshot = next.clone();
        self.persist(session_id, &next);
        self.publish(&next);
    }

    /// Drop a closed session's state and persisted file.
    pub fn remove_session(&self, session_id: SessionId) {
        let removed = lock_unpoisoned(&self.sessions).remove(&session_id);
        if removed.is_some() {
            self.remove_persisted(session_id);
        }
    }

    /// Every live session snapshot in ascending session id order.
    pub fn list(&self) -> AgentListResult {
        let mut entries: Vec<(SessionId, AgentSnapshot)> = lock_unpoisoned(&self.sessions)
            .iter()
            .map(|(id, state)| (*id, state.snapshot.clone()))
            .collect();
        entries.sort_unstable_by_key(|(id, _)| *id);
        AgentListResult {
            agents: entries.into_iter().map(|(_, snapshot)| snapshot).collect(),
        }
    }

    /// Complete current snapshot of one session, including its pending queue.
    pub fn snapshot(&self, session_id: SessionId) -> Result<AgentSnapshot, AgentHostError> {
        lock_unpoisoned(&self.sessions)
            .get(&session_id)
            .map(|state| state.snapshot.clone())
            .ok_or(AgentHostError::NotFound(session_id))
    }

    /// Report one pending interaction manually. A new id is appended in
    /// creation order with `created_seq` set to the new snapshot sequence; a
    /// repeated id keeps its queue position and only updates changed fields.
    /// A manual report takes ownership of the id (including an id that was
    /// earlier populated from metadata), so later metadata reconciliation
    /// neither updates nor retracts it until it is resolved or cleared.
    pub fn report_pending(
        &self,
        session_id: SessionId,
        interaction_id: impl Into<String>,
        kind: impl Into<String>,
        prompt: impl Into<String>,
    ) -> Result<AgentSnapshot, AgentHostError> {
        let interaction_id = interaction_id.into();
        let kind = kind.into();
        let prompt = prompt.into();
        let mut sessions = lock_unpoisoned(&self.sessions);
        let state = sessions
            .get_mut(&session_id)
            .ok_or(AgentHostError::NotFound(session_id))?;
        let AgentSessionState {
            snapshot, sources, ..
        } = state;
        let changed = if let Some(existing) = snapshot
            .pending
            .iter_mut()
            .find(|pending| pending.id == interaction_id)
        {
            if existing.kind == kind && existing.prompt == prompt {
                false
            } else {
                existing.kind = kind;
                existing.prompt = prompt;
                true
            }
        } else {
            let created_seq = snapshot.seq + 1;
            snapshot.pending.push(PendingInteraction {
                id: interaction_id.clone(),
                kind,
                prompt,
                created_seq,
            });
            true
        };
        sources.insert(interaction_id, PendingSource::Manual);
        if !changed {
            return Ok(snapshot.clone());
        }
        snapshot.seq += 1;
        let next = snapshot.clone();
        self.persist(session_id, &next);
        self.publish(&next);
        Ok(next)
    }

    /// Resolve one pending interaction for `agent.respond`: removes it,
    /// advances `seq`, persists and publishes. The caller writes the reply
    /// through `SessionHost::input` only after this succeeds. Unknown ids and
    /// already resolved ids return
    /// [`AgentHostError::InteractionNotFound`] without changing state.
    /// Resolving a canonical entry suppresses the same unchanged canonical
    /// record until metadata drops it or reports different content.
    pub fn resolve_pending(
        &self,
        session_id: SessionId,
        interaction_id: &str,
    ) -> Result<AgentSnapshot, AgentHostError> {
        self.remove_pending(session_id, interaction_id)
    }

    /// Retract one pending interaction without replying, for example when the
    /// prompt disappeared from the terminal. Canonical entries are suppressed
    /// exactly like [`Self::resolve_pending`]; manually reported entries are
    /// only removed from the queue.
    pub fn clear_pending(
        &self,
        session_id: SessionId,
        interaction_id: &str,
    ) -> Result<AgentSnapshot, AgentHostError> {
        self.remove_pending(session_id, interaction_id)
    }

    fn remove_pending(
        &self,
        session_id: SessionId,
        interaction_id: &str,
    ) -> Result<AgentSnapshot, AgentHostError> {
        let mut sessions = lock_unpoisoned(&self.sessions);
        let state = sessions
            .get_mut(&session_id)
            .ok_or(AgentHostError::NotFound(session_id))?;
        let AgentSessionState {
            snapshot,
            sources,
            suppressed,
        } = state;
        let Some(index) = snapshot
            .pending
            .iter()
            .position(|pending| pending.id == interaction_id)
        else {
            return Err(AgentHostError::InteractionNotFound {
                session_id,
                interaction_id: interaction_id.to_string(),
            });
        };
        let removed = snapshot.pending.remove(index);
        if sources.remove(&removed.id) == Some(PendingSource::Canonical) {
            suppressed.insert(removed.id.clone(), (removed.kind, removed.prompt));
        }
        snapshot.seq += 1;
        let next = snapshot.clone();
        self.persist(session_id, &next);
        self.publish(&next);
        Ok(next)
    }

    /// Independent live push stream for one connection.
    pub fn agent_stream(&self) -> AgentStream {
        self.broadcast.subscribe(None)
    }

    /// Like [`Self::agent_stream`], and also invokes `wake` after pushes are
    /// queued so a transport loop blocked on input can poll promptly.
    pub fn agent_stream_with_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) -> AgentStream {
        self.broadcast.subscribe(Some(wake))
    }

    fn publish(&self, snapshot: &AgentSnapshot) {
        let envelope = AgentChangedEnvelope {
            session_id: snapshot.session_id.clone(),
            seq: snapshot.seq,
            snapshot: snapshot.clone(),
        };
        self.broadcast.publish(envelope);
    }

    fn persist(&self, session_id: SessionId, snapshot: &AgentSnapshot) {
        let Some(dir) = &self.state_dir else {
            return;
        };
        let path = snapshot_path(dir, session_id);
        let bytes = match serde_json::to_vec(snapshot) {
            Ok(bytes) => bytes,
            Err(error) => {
                warn!("failed to encode agent snapshot for session {session_id}: {error}");
                return;
            }
        };
        if let Err(error) = write_atomic(&path, &bytes) {
            warn!(
                "failed to persist agent snapshot for session {session_id} at {}: {error}",
                path.display()
            );
        }
    }

    fn remove_persisted(&self, session_id: SessionId) {
        let Some(dir) = &self.state_dir else {
            return;
        };
        let path = snapshot_path(dir, session_id);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => warn!(
                "failed to remove agent snapshot for session {session_id} at {}: {error}",
                path.display()
            ),
        }
    }
}

impl Default for AgentHost {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(name: &str, status: SessionStatus) -> SessionMeta {
        SessionMeta {
            name: name.to_string(),
            title: None,
            task: None,
            status,
            started_at: std::time::Instant::now(),
            status_since_ms: 0,
            last_output_ms: None,
            last_input_ms: None,
            bytes_out: 0,
            activity: [0; cob_agent::ACTIVITY_BUCKETS],
            exit_code: None,
            ended_ms: None,
            agent: None,
            agent_source: None,
            finished_unread: false,
            diagnostics: cob_agent::AgentDiagnostics::default(),
            program_status: Vec::new(),
            pending_interactions: Vec::new(),
        }
    }

    fn claude_agent() -> AgentRef {
        AgentRef::new("claude", "Claude Code", "claude", "#d97757")
            .with_version(Some("2.1.0".into()))
    }

    #[test]
    fn agent_host_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<AgentHost>();
    }

    #[test]
    fn unknown_or_non_agent_session_keeps_terminal_projection() {
        let host = AgentHost::new();
        let mut state = meta("bash", SessionStatus::Idle);
        state.title = Some("bash".into());
        host.register_session(5, &state, Some("/srv".into()));

        let snapshot = host.snapshot(5).unwrap();
        assert_eq!(snapshot.session_id, "5");
        assert_eq!(snapshot.seq, 1);
        assert_eq!(snapshot.status, AgentStatusDto::Idle);
        assert_eq!(snapshot.agent, None);
        assert_eq!(snapshot.title.as_deref(), Some("bash"));
        assert_eq!(snapshot.cwd.as_deref(), Some("/srv"));
        assert!(snapshot.running);
        assert!(snapshot.pending.is_empty());

        // Status still follows the session metadata even without an agent.
        let mut working = state.clone();
        working.status = SessionStatus::Working;
        host.sync_session(5, &working, Some("/srv".into()));
        assert_eq!(host.snapshot(5).unwrap().status, AgentStatusDto::Working);
        assert_eq!(host.snapshot(5).unwrap().agent, None);

        assert_eq!(host.snapshot(99), Err(AgentHostError::NotFound(99)));
        assert_eq!(
            host.report_pending(99, "p-1", "permission", "Allow?"),
            Err(AgentHostError::NotFound(99))
        );
    }

    #[test]
    fn agent_identity_and_metadata_map_into_snapshot() {
        let host = AgentHost::new();
        let mut state = meta("claude", SessionStatus::Working);
        state.title = Some("fix tests".into());
        state.task = Some("run cargo test".into());
        state.agent = Some(claude_agent());
        host.register_session(3, &state, Some("/srv/app".into()));

        let snapshot = host.snapshot(3).unwrap();
        assert_eq!(snapshot.status, AgentStatusDto::Working);
        assert_eq!(
            snapshot.agent,
            Some(AgentIdentity {
                id: "claude".into(),
                name: Some("Claude Code".into()),
                version: Some("2.1.0".into()),
            })
        );
        assert_eq!(snapshot.title.as_deref(), Some("fix tests"));
        assert_eq!(snapshot.task.as_deref(), Some("run cargo test"));

        // Exiting flips running and records the exit code.
        let mut exited = state;
        exited.status = SessionStatus::Exited;
        exited.exit_code = Some(7);
        exited.ended_ms = Some(100);
        host.sync_session(3, &exited, Some("/srv/app".into()));
        let snapshot = host.snapshot(3).unwrap();
        assert_eq!(snapshot.status, AgentStatusDto::Exited);
        assert_eq!(snapshot.exit_code, Some(7));
        assert!(!snapshot.running);
    }

    #[test]
    fn metadata_changes_advance_seq_monotonically_and_publish_reasons() {
        let host = AgentHost::new();
        let stream = host.agent_stream();
        let mut state = meta("claude", SessionStatus::Starting);
        state.agent = Some(claude_agent());
        host.register_session(1, &state, None);
        let first = stream.drain();
        assert_eq!(first.pushes.len(), 1);
        assert_eq!(first.pushes[0].seq, 1);
        assert_eq!(first.pushes[0].session_id, "1");
        assert_eq!(first.pushes[0].snapshot.seq, 1);

        // Unchanged metadata is a no-op: no seq bump and no push.
        host.sync_session(1, &state, None);
        assert_eq!(host.snapshot(1).unwrap().seq, 1);
        assert!(stream.drain().pushes.is_empty());

        let mut changes = 0;
        let mut apply = |label: &str, change: &dyn Fn(&mut SessionMeta), cwd: Option<&str>| {
            change(&mut state);
            host.sync_session(1, &state, cwd.map(str::to_string));
            changes += 1;
            let snapshot = host.snapshot(1).unwrap();
            assert_eq!(snapshot.seq, 1 + changes, "{label}");
            let drain = stream.drain();
            assert_eq!(drain.pushes.len(), 1, "{label}");
            assert_eq!(drain.pushes[0].seq, snapshot.seq, "{label}");
            assert_eq!(drain.pushes[0].snapshot, snapshot, "{label}");
        };

        apply("status", &|m| m.status = SessionStatus::Working, None);
        apply("thinking", &|m| m.status = SessionStatus::Thinking, None);
        apply("title", &|m| m.title = Some("t".into()), None);
        apply("task", &|m| m.task = Some("task".into()), None);
        apply(
            "agent",
            &|m| m.agent = Some(AgentRef::new("codex", "Codex", "codex", "#000")),
            None,
        );
        apply("cwd", &|_| {}, Some("/tmp"));
        apply(
            "exit",
            &|m| {
                m.status = SessionStatus::Exited;
                m.exit_code = Some(0);
                m.ended_ms = Some(50);
            },
            Some("/tmp"),
        );

        let seqs: Vec<u64> = {
            host.sync_session(1, &state, Some("/tmp".into()));
            assert_eq!(host.snapshot(1).unwrap().seq, 1 + changes);
            // Pending changes also advance the same monotonic sequence.
            let s1 = host
                .report_pending(1, "p-1", "permission", "Allow?")
                .unwrap();
            let s2 = host.report_pending(1, "p-2", "question", "Which?").unwrap();
            let s3 = host.resolve_pending(1, "p-1").unwrap();
            vec![s1.seq, s2.seq, s3.seq]
        };
        assert_eq!(seqs, vec![9, 10, 11]);
        assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn pending_interactions_keep_creation_order_and_respond_resolution() {
        let host = AgentHost::new();
        let stream = host.agent_stream();
        host.register_session(2, &meta("claude", SessionStatus::Blocked), None);
        stream.drain();

        let first = host
            .report_pending(2, "p-1", "permission", "Allow edit?")
            .unwrap();
        assert_eq!(first.seq, 2);
        assert_eq!(first.pending.len(), 1);
        assert_eq!(
            first.pending[0],
            PendingInteraction {
                id: "p-1".into(),
                kind: "permission".into(),
                prompt: "Allow edit?".into(),
                created_seq: 2,
            }
        );

        let second = host
            .report_pending(2, "p-2", "question", "Continue?")
            .unwrap();
        assert_eq!(second.seq, 3);
        let ids: Vec<&str> = second.pending.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["p-1", "p-2"]);
        assert_eq!(second.pending[1].created_seq, 3);
        let pushed = stream.drain();
        assert_eq!(
            pushed
                .pushes
                .iter()
                .map(|push| push.seq)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );

        // Re-reporting the same id with identical fields is idempotent and
        // keeps the queue position; changed fields update in place.
        let same = host
            .report_pending(2, "p-1", "permission", "Allow edit?")
            .unwrap();
        assert_eq!(same.seq, 3);
        assert!(stream.drain().pushes.is_empty());
        let updated = host
            .report_pending(2, "p-1", "permission", "Allow edits?")
            .unwrap();
        assert_eq!(updated.seq, 4);
        assert_eq!(updated.pending[0].prompt, "Allow edits?");
        assert_eq!(updated.pending[0].created_seq, 2);
        assert_eq!(updated.pending[1].id, "p-2");

        let pushes = stream.drain();
        assert_eq!(pushes.pushes.last().unwrap().seq, 4);
        assert_eq!(pushes.pushes.last().unwrap().snapshot, updated);

        // Resolving removes only that entry and advances seq.
        let resolved = host.resolve_pending(2, "p-1").unwrap();
        assert_eq!(resolved.seq, 5);
        let ids: Vec<&str> = resolved.pending.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["p-2"]);
        assert_eq!(stream.drain().pushes.last().unwrap().seq, 5);

        // Repeated and unknown ids fail without mutating state.
        assert_eq!(
            host.resolve_pending(2, "p-1"),
            Err(AgentHostError::InteractionNotFound {
                session_id: 2,
                interaction_id: "p-1".into(),
            })
        );
        assert_eq!(host.snapshot(2).unwrap(), resolved);
        assert!(stream.drain().pushes.is_empty());
        assert_eq!(
            host.clear_pending(2, "missing").unwrap_err(),
            AgentHostError::InteractionNotFound {
                session_id: 2,
                interaction_id: "missing".into(),
            }
        );
        let cleared = host.clear_pending(2, "p-2").unwrap();
        assert!(cleared.pending.is_empty());
        assert_eq!(cleared.seq, 6);
    }

    #[test]
    fn list_orders_sessions_by_id_and_remove_cleans_state() {
        let host = AgentHost::new();
        host.register_session(10, &meta("ten", SessionStatus::Idle), None);
        host.register_session(2, &meta("two", SessionStatus::Idle), None);
        let listed = host.list();
        let ids: Vec<&str> = listed
            .agents
            .iter()
            .map(|snapshot| snapshot.session_id.as_str())
            .collect();
        assert_eq!(ids, vec!["2", "10"]);

        host.remove_session(2);
        assert_eq!(host.snapshot(2), Err(AgentHostError::NotFound(2)));
        let listed = host.list();
        let ids: Vec<&str> = listed
            .agents
            .iter()
            .map(|snapshot| snapshot.session_id.as_str())
            .collect();
        assert_eq!(ids, vec!["10"]);

        // A late monitor update after removal never resurrects the session.
        host.sync_session(2, &meta("two", SessionStatus::Working), None);
        assert_eq!(host.snapshot(2), Err(AgentHostError::NotFound(2)));
    }

    #[test]
    fn state_dir_persists_atomically_updates_and_removes_but_never_revives() {
        let temp = tempfile::tempdir().unwrap();
        let agents_dir = temp.path().join("state").join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();

        // A file left by a previous process does not become a live session.
        let stale = AgentSnapshot {
            session_id: "42".into(),
            seq: 9,
            status: AgentStatusDto::Idle,
            agent: None,
            title: Some("stale".into()),
            task: None,
            cwd: None,
            exit_code: None,
            running: true,
            finished_unread: false,
            pending: Vec::new(),
            program_status: Vec::new(),
        };
        write_atomic(
            &agents_dir.join("42.json"),
            &serde_json::to_vec(&stale).unwrap(),
        )
        .unwrap();

        let host = AgentHost::new().with_state_dir(&agents_dir);
        assert!(host.list().agents.is_empty());
        assert_eq!(host.snapshot(42), Err(AgentHostError::NotFound(42)));

        host.register_session(42, &meta("claude", SessionStatus::Working), None);
        let path = agents_dir.join("42.json");
        let written: AgentSnapshot =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written, host.snapshot(42).unwrap());
        assert_eq!(written.seq, 1);

        let pending = host
            .report_pending(42, "p-1", "permission", "Allow?")
            .unwrap();
        let written: AgentSnapshot =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written, pending);
        assert_eq!(written.pending.len(), 1);

        // No temporary files remain after atomic writes.
        let leftovers: Vec<_> = std::fs::read_dir(&agents_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );

        host.remove_session(42);
        assert!(!path.exists());
        assert!(host.list().agents.is_empty());
    }

    #[test]
    fn push_stream_reports_lagged_sessions_when_the_queue_overflows() {
        let host = AgentHost::new().with_push_queue_limit(2);
        let stream = host.agent_stream();
        let mut state = meta("claude", SessionStatus::Starting);
        host.register_session(1, &state, None);
        for status in [
            SessionStatus::Working,
            SessionStatus::Thinking,
            SessionStatus::Waiting,
        ] {
            state.status = status;
            host.sync_session(1, &state, None);
        }
        // Sequence 1..=4 published with a limit of 2: 1 and 2 were dropped.
        let drain = stream.drain();
        let seqs: Vec<u64> = drain.pushes.iter().map(|push| push.seq).collect();
        assert_eq!(seqs, vec![3, 4]);
        assert_eq!(drain.lagged, vec!["1".to_string()]);
        assert_eq!(
            drain.pushes.last().unwrap().snapshot.status,
            AgentStatusDto::Waiting
        );
        let drain = stream.drain();
        assert!(drain.pushes.is_empty());
        assert!(drain.lagged.is_empty());
    }

    #[test]
    fn wake_callback_fires_for_each_published_push() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let host = AgentHost::new();
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        let stream = host.agent_stream_with_wake(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        host.register_session(1, &meta("s", SessionStatus::Idle), None);
        let _ = stream.drain();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    fn canonical(
        id: &str,
        kind: Option<cob_agent::Kind>,
        title: Option<&str>,
        msg: Option<&str>,
    ) -> cob_agent::PendingInteraction {
        cob_agent::PendingInteraction {
            id: id.to_string(),
            kind,
            progress: None,
            app: Some("claude".to_string()),
            title: title.map(str::to_string),
            msg: msg.map(str::to_string),
        }
    }

    fn pending_ids(snapshot: &AgentSnapshot) -> Vec<&str> {
        snapshot
            .pending
            .iter()
            .map(|pending| pending.id.as_str())
            .collect()
    }

    #[test]
    fn canonical_blocked_records_map_kind_prompt_and_root_id() {
        let host = AgentHost::new();
        let mut state = meta("claude", SessionStatus::Blocked);
        state.agent = Some(claude_agent());
        state.pending_interactions = vec![
            canonical("", None, Some("Root prompt"), None),
            canonical(
                "p-1",
                Some(cob_agent::Kind::Permission),
                Some("ignored title"),
                Some("Allow edit?"),
            ),
            canonical("p-2", Some(cob_agent::Kind::Question), Some("Which?"), None),
            canonical("p-3", Some(cob_agent::Kind::Auth), None, Some("Sign in")),
            // Duplicate ids keep their first position and fields.
            canonical(
                "p-1",
                Some(cob_agent::Kind::Auth),
                None,
                Some("duplicate ignored"),
            ),
        ];
        host.register_session(7, &state, Some("/srv".into()));

        let snapshot = host.snapshot(7).unwrap();
        assert_eq!(snapshot.seq, 1);
        assert_eq!(
            snapshot.pending,
            vec![
                PendingInteraction {
                    id: String::new(),
                    kind: "blocked".into(),
                    prompt: "Root prompt".into(),
                    created_seq: 1,
                },
                PendingInteraction {
                    id: "p-1".into(),
                    kind: "permission".into(),
                    prompt: "Allow edit?".into(),
                    created_seq: 1,
                },
                PendingInteraction {
                    id: "p-2".into(),
                    kind: "question".into(),
                    prompt: "Which?".into(),
                    created_seq: 1,
                },
                PendingInteraction {
                    id: "p-3".into(),
                    kind: "auth".into(),
                    prompt: "Sign in".into(),
                    created_seq: 1,
                },
            ]
        );
    }

    #[test]
    fn canonical_pending_sync_is_idempotent_updates_and_appends_in_one_bump() {
        let host = AgentHost::new();
        let stream = host.agent_stream();
        let mut state = meta("claude", SessionStatus::Blocked);
        state.agent = Some(claude_agent());
        let first = canonical("a", Some(cob_agent::Kind::Permission), None, Some("Allow?"));
        let second = canonical("b", Some(cob_agent::Kind::Question), None, Some("Which?"));
        state.pending_interactions = vec![first.clone(), second.clone()];
        host.register_session(3, &state, None);
        let initial = host.snapshot(3).unwrap();
        assert_eq!(pending_ids(&initial), vec!["a", "b"]);
        assert_eq!(initial.seq, 1);
        let drained = stream.drain();
        assert_eq!(drained.pushes.len(), 1);
        assert_eq!(drained.pushes[0].seq, 1);
        assert_eq!(drained.pushes[0].snapshot, initial);

        // Identical metadata, even in a different order, is a no-op: the
        // queue keeps first-discovery order and `created_seq` values.
        state.pending_interactions = vec![second.clone(), first.clone()];
        host.sync_session(3, &state, None);
        assert_eq!(host.snapshot(3).unwrap(), initial);
        assert!(stream.drain().pushes.is_empty());

        // One sync that updates `a` and discovers `c` and `d` bumps `seq` once,
        // publishes one snapshot and gives every new entry that same seq.
        let updated_a = canonical(
            "a",
            Some(cob_agent::Kind::Permission),
            None,
            Some("Allow edits?"),
        );
        let third = canonical("c", Some(cob_agent::Kind::Auth), None, Some("Login"));
        let fourth = canonical("d", None, Some("Fallback title"), None);
        state.pending_interactions = vec![
            second.clone(),
            updated_a.clone(),
            third.clone(),
            fourth.clone(),
        ];
        host.sync_session(3, &state, None);
        let snapshot = host.snapshot(3).unwrap();
        assert_eq!(snapshot.seq, 2);
        assert_eq!(
            snapshot.pending,
            vec![
                PendingInteraction {
                    id: "a".into(),
                    kind: "permission".into(),
                    prompt: "Allow edits?".into(),
                    created_seq: 1,
                },
                PendingInteraction {
                    id: "b".into(),
                    kind: "question".into(),
                    prompt: "Which?".into(),
                    created_seq: 1,
                },
                PendingInteraction {
                    id: "c".into(),
                    kind: "auth".into(),
                    prompt: "Login".into(),
                    created_seq: 2,
                },
                PendingInteraction {
                    id: "d".into(),
                    kind: "blocked".into(),
                    prompt: "Fallback title".into(),
                    created_seq: 2,
                },
            ]
        );
        let pushed = stream.drain();
        assert_eq!(pushed.pushes.len(), 1);
        assert_eq!(pushed.pushes[0].seq, 2);
        assert_eq!(pushed.pushes[0].snapshot, snapshot);

        // Canonical entries that disappear from metadata are retracted.
        state.pending_interactions = vec![updated_a, third];
        host.sync_session(3, &state, None);
        let snapshot = host.snapshot(3).unwrap();
        assert_eq!(snapshot.seq, 3);
        assert_eq!(pending_ids(&snapshot), vec!["a", "c"]);
        let pushed = stream.drain();
        assert_eq!(pushed.pushes.len(), 1);
        assert_eq!(pushed.pushes[0].seq, 3);
        assert_eq!(pushed.pushes[0].snapshot, snapshot);

        // A repeated unchanged sync does not advance seq, persist or publish.
        host.sync_session(3, &state, None);
        assert_eq!(host.snapshot(3).unwrap(), snapshot);
        assert!(stream.drain().pushes.is_empty());
    }

    #[test]
    fn canonical_and_manual_pending_sources_are_isolated() {
        let host = AgentHost::new();
        let mut state = meta("claude", SessionStatus::Blocked);
        state.agent = Some(claude_agent());
        let canonical_a = canonical("a", Some(cob_agent::Kind::Permission), None, Some("Allow?"));
        state.pending_interactions = vec![canonical_a.clone()];
        host.register_session(4, &state, None);

        let with_manual = host.report_pending(4, "m", "question", "Manual?").unwrap();
        assert_eq!(with_manual.seq, 2);
        assert_eq!(pending_ids(&with_manual), vec!["a", "m"]);

        // A manual report for a canonical id updates it in place and makes it
        // manual-owned, so metadata no longer retracts or rewrites it.
        let claimed = host
            .report_pending(4, "a", "question", "Manual override?")
            .unwrap();
        assert_eq!(claimed.seq, 3);
        assert_eq!(pending_ids(&claimed), vec!["a", "m"]);
        assert_eq!(claimed.pending[0].kind, "question");
        assert_eq!(claimed.pending[0].prompt, "Manual override?");
        assert_eq!(claimed.pending[0].created_seq, 1);

        let canonical_b = canonical("b", Some(cob_agent::Kind::Auth), None, Some("Login"));
        state.pending_interactions = vec![canonical_a, canonical_b];
        host.sync_session(4, &state, None);
        let snapshot = host.snapshot(4).unwrap();
        assert_eq!(snapshot.seq, 4);
        assert_eq!(pending_ids(&snapshot), vec!["a", "m", "b"]);
        assert_eq!(snapshot.pending[0].kind, "question");
        assert_eq!(snapshot.pending[0].prompt, "Manual override?");
        assert_eq!(snapshot.pending[2].created_seq, 4);

        // Empty metadata retracts only canonical entries; manual entries stay.
        state.pending_interactions.clear();
        host.sync_session(4, &state, None);
        let snapshot = host.snapshot(4).unwrap();
        assert_eq!(snapshot.seq, 5);
        assert_eq!(pending_ids(&snapshot), vec!["a", "m"]);
        assert_eq!(snapshot.pending[0].created_seq, 1);
        assert_eq!(snapshot.pending[1].created_seq, 2);
    }

    #[test]
    fn resolved_or_cleared_canonical_pending_does_not_resurrect_from_unchanged_meta() {
        let host = AgentHost::new();
        let stream = host.agent_stream();
        let mut state = meta("claude", SessionStatus::Blocked);
        state.agent = Some(claude_agent());
        let original = canonical("a", Some(cob_agent::Kind::Permission), None, Some("Allow?"));
        state.pending_interactions = vec![original];
        host.register_session(9, &state, None);
        let _ = stream.drain();

        let resolved = host.resolve_pending(9, "a").unwrap();
        assert_eq!(resolved.seq, 2);
        assert!(resolved.pending.is_empty());
        let _ = stream.drain();

        // An unchanged canonical record does not re-enter after respond.
        host.sync_session(9, &state, None);
        assert_eq!(host.snapshot(9).unwrap().seq, 2);
        assert!(host.snapshot(9).unwrap().pending.is_empty());
        assert!(stream.drain().pushes.is_empty());

        // Changed canonical content counts as a new report; both entries found
        // in this sync share the bumped seq.
        let changed = canonical(
            "a",
            Some(cob_agent::Kind::Permission),
            None,
            Some("Allow edits?"),
        );
        let other = canonical("b", Some(cob_agent::Kind::Question), None, Some("Which?"));
        state.pending_interactions = vec![changed.clone(), other.clone()];
        host.sync_session(9, &state, None);
        let snapshot = host.snapshot(9).unwrap();
        assert_eq!(snapshot.seq, 3);
        assert_eq!(pending_ids(&snapshot), vec!["a", "b"]);
        assert!(snapshot.pending.iter().all(|p| p.created_seq == 3));
        let pushed = stream.drain();
        assert_eq!(pushed.pushes.len(), 1);
        assert_eq!(pushed.pushes[0].seq, 3);

        // clear_pending suppresses the canonical entry exactly like respond.
        let cleared = host.clear_pending(9, "a").unwrap();
        assert_eq!(cleared.seq, 4);
        assert_eq!(pending_ids(&cleared), vec!["b"]);
        let _ = stream.drain();
        host.sync_session(9, &state, None);
        assert_eq!(host.snapshot(9).unwrap().seq, 4);
        assert_eq!(pending_ids(&host.snapshot(9).unwrap()), vec!["b"]);
        assert!(stream.drain().pushes.is_empty());

        // Once the record leaves metadata, the suppression is dropped. Its
        // disappearance alone is not an observable snapshot change.
        state.pending_interactions = vec![other.clone()];
        host.sync_session(9, &state, None);
        let snapshot = host.snapshot(9).unwrap();
        assert_eq!(snapshot.seq, 4);
        assert_eq!(pending_ids(&snapshot), vec!["b"]);
        assert!(stream.drain().pushes.is_empty());

        // A later report can enter again as a new entry appended at the end.
        state.pending_interactions = vec![changed, other];
        host.sync_session(9, &state, None);
        let snapshot = host.snapshot(9).unwrap();
        assert_eq!(snapshot.seq, 5);
        assert_eq!(pending_ids(&snapshot), vec!["b", "a"]);
        assert_eq!(snapshot.pending[1].created_seq, 5);
    }

    #[test]
    fn agent_none_sessions_keep_pending_empty_and_retract_canonical_entries() {
        let host = AgentHost::new();
        host.register_session(11, &meta("bash", SessionStatus::Idle), None);
        let snapshot = host.snapshot(11).unwrap();
        assert_eq!(snapshot.agent, None);
        assert!(snapshot.pending.is_empty());

        let mut state = meta("claude", SessionStatus::Blocked);
        state.agent = Some(claude_agent());
        state.pending_interactions = vec![canonical(
            "a",
            Some(cob_agent::Kind::Permission),
            None,
            Some("Allow?"),
        )];
        host.register_session(12, &state, None);
        assert_eq!(pending_ids(&host.snapshot(12).unwrap()), vec!["a"]);

        // T40 emits an empty pending list once no agent is attributed; the
        // snapshot follows the metadata while status still comes from `status`.
        let mut no_agent = meta("bash", SessionStatus::Blocked);
        no_agent.pending_interactions = Vec::new();
        host.sync_session(12, &no_agent, None);
        let snapshot = host.snapshot(12).unwrap();
        assert_eq!(snapshot.agent, None);
        assert_eq!(snapshot.status, AgentStatusDto::Blocked);
        assert!(snapshot.pending.is_empty());
    }

    #[test]
    fn persisted_snapshots_include_canonical_pending() {
        let temp = tempfile::tempdir().unwrap();
        let agents_dir = temp.path().join("state").join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let host = AgentHost::new().with_state_dir(&agents_dir);

        let mut state = meta("claude", SessionStatus::Blocked);
        state.agent = Some(claude_agent());
        let first = canonical("a", Some(cob_agent::Kind::Permission), None, Some("Allow?"));
        state.pending_interactions = vec![first];
        host.register_session(21, &state, None);

        let path = agents_dir.join("21.json");
        let written: AgentSnapshot =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let snapshot = host.snapshot(21).unwrap();
        assert_eq!(written, snapshot);
        assert_eq!(written.pending.len(), 1);
        assert_eq!(written.pending[0].id, "a");
        assert_eq!(written.pending[0].created_seq, 1);

        state.pending_interactions.push(canonical(
            "b",
            Some(cob_agent::Kind::Question),
            None,
            Some("Which?"),
        ));
        host.sync_session(21, &state, None);
        let written: AgentSnapshot =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let snapshot = host.snapshot(21).unwrap();
        assert_eq!(written, snapshot);
        assert_eq!(written.seq, 2);
        assert_eq!(
            written
                .pending
                .iter()
                .map(|pending| (pending.id.as_str(), pending.created_seq))
                .collect::<Vec<_>>(),
            vec![("a", 1), ("b", 2)]
        );

        host.remove_session(21);
        assert!(!path.exists());
    }

    fn program_record(
        id: &str,
        state: ProgramState,
        kind: Option<cob_agent::Kind>,
        progress: Option<u8>,
        app: Option<&str>,
        title: Option<&str>,
        msg: Option<&str>,
    ) -> cob_agent::ProgramRecord {
        cob_agent::ProgramRecord {
            id: id.to_string(),
            record: cob_agent::Record {
                state,
                kind,
                progress,
                app: app.map(str::to_string),
                title: title.map(str::to_string),
                msg: msg.map(str::to_string),
            },
        }
    }

    #[test]
    fn program_status_records_map_in_order_with_root_id_and_optional_fields() {
        let host = AgentHost::new();
        let mut state = meta("claude", SessionStatus::Blocked);
        state.agent = Some(claude_agent());
        state.program_status = vec![
            program_record(
                "",
                ProgramState::Blocked,
                Some(cob_agent::Kind::Permission),
                Some(80),
                Some("claude"),
                Some("Root"),
                Some("Allow?"),
            ),
            program_record(
                "us-east/push",
                ProgramState::Working,
                None,
                Some(40),
                None,
                None,
                Some("Pushing"),
            ),
            program_record(
                "task",
                ProgramState::Done,
                None,
                None,
                Some("codex"),
                None,
                None,
            ),
        ];
        host.register_session(31, &state, None);

        let snapshot = host.snapshot(31).unwrap();
        assert_eq!(
            snapshot.program_status,
            vec![
                ProgramStatusRecord {
                    id: String::new(),
                    state: ProgramStateDto::Blocked,
                    kind: Some("permission".into()),
                    progress: Some(80),
                    app: Some("claude".into()),
                    title: Some("Root".into()),
                    msg: Some("Allow?".into()),
                },
                ProgramStatusRecord {
                    id: "us-east/push".into(),
                    state: ProgramStateDto::Working,
                    kind: None,
                    progress: Some(40),
                    app: None,
                    title: None,
                    msg: Some("Pushing".into()),
                },
                ProgramStatusRecord {
                    id: "task".into(),
                    state: ProgramStateDto::Done,
                    kind: None,
                    progress: None,
                    app: Some("codex".into()),
                    title: None,
                    msg: None,
                },
            ]
        );
    }

    #[test]
    fn program_status_only_change_bumps_once_publishes_and_persists() {
        let temp = tempfile::tempdir().unwrap();
        let agents_dir = temp.path().join("state").join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let host = AgentHost::new().with_state_dir(&agents_dir);
        let stream = host.agent_stream();

        let mut state = meta("claude", SessionStatus::Blocked);
        state.agent = Some(claude_agent());
        host.register_session(32, &state, None);
        let initial = host.snapshot(32).unwrap();
        assert_eq!(initial.seq, 1);
        assert!(initial.program_status.is_empty());
        assert_eq!(stream.drain().pushes.len(), 1);

        state.program_status = vec![program_record(
            "deploy",
            ProgramState::Blocked,
            Some(cob_agent::Kind::Question),
            Some(10),
            Some("deploy"),
            Some("Deploy"),
            Some("Continue?"),
        )];
        host.sync_session(32, &state, None);
        let snapshot = host.snapshot(32).unwrap();
        assert_eq!(snapshot.seq, 2);
        assert_eq!(snapshot.program_status.len(), 1);
        let pushes = stream.drain();
        assert_eq!(pushes.pushes.len(), 1);
        assert_eq!(pushes.pushes[0].seq, 2);
        assert_eq!(pushes.pushes[0].snapshot, snapshot);

        let path = agents_dir.join("32.json");
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["program_status"][0]["id"], "deploy");
        assert_eq!(raw["program_status"][0]["state"], "blocked");
        assert_eq!(raw["program_status"][0]["kind"], "question");
        assert_eq!(raw["program_status"][0]["progress"], 10);
        let written: AgentSnapshot =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written, snapshot);

        // Unchanged metadata, including unchanged records, is a no-op.
        host.sync_session(32, &state, None);
        assert_eq!(host.snapshot(32).unwrap().seq, 2);
        assert!(stream.drain().pushes.is_empty());

        // Clearing the records is another single bump and the empty list is
        // omitted from the persisted JSON again.
        state.program_status.clear();
        host.sync_session(32, &state, None);
        let snapshot = host.snapshot(32).unwrap();
        assert_eq!(snapshot.seq, 3);
        assert!(snapshot.program_status.is_empty());
        assert_eq!(stream.drain().pushes.len(), 1);
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(raw.get("program_status").is_none());
    }

    #[test]
    fn finished_unread_change_bumps_once_persists_and_publishes() {
        let temp = tempfile::tempdir().unwrap();
        let agents_dir = temp.path().join("state").join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let host = AgentHost::new().with_state_dir(&agents_dir);
        let stream = host.agent_stream();

        let mut state = meta("claude", SessionStatus::Idle);
        state.agent = Some(claude_agent());
        state.finished_unread = true;
        host.register_session(41, &state, None);
        let initial = host.snapshot(41).unwrap();
        assert!(initial.finished_unread);
        assert_eq!(initial.seq, 1);
        let pushed = stream.drain();
        assert_eq!(pushed.pushes.len(), 1);
        assert!(pushed.pushes[0].snapshot.finished_unread);

        let path = agents_dir.join("41.json");
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["finished_unread"], true);
        let written: AgentSnapshot =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written, initial);

        // Unchanged metadata, including the latch, is a no-op.
        host.sync_session(41, &state, None);
        assert_eq!(host.snapshot(41).unwrap().seq, 1);
        assert!(stream.drain().pushes.is_empty());

        // Changing only `finished_unread` bumps once, persists once and
        // publishes one complete snapshot.
        state.finished_unread = false;
        host.sync_session(41, &state, None);
        let snapshot = host.snapshot(41).unwrap();
        assert_eq!(snapshot.seq, 2);
        assert!(!snapshot.finished_unread);
        let pushed = stream.drain();
        assert_eq!(pushed.pushes.len(), 1);
        assert_eq!(pushed.pushes[0].seq, 2);
        assert_eq!(pushed.pushes[0].snapshot, snapshot);
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw["finished_unread"], false);
        let written: AgentSnapshot =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written, snapshot);
    }

    #[test]
    fn no_agent_session_keeps_program_status_empty() {
        let host = AgentHost::new();
        let mut state = meta("bash", SessionStatus::Idle);
        state.program_status = Vec::new();
        host.register_session(33, &state, None);
        let snapshot = host.snapshot(33).unwrap();
        assert_eq!(snapshot.agent, None);
        assert!(snapshot.program_status.is_empty());
    }
}
