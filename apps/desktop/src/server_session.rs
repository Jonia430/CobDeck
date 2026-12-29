//! Desktop adapter that bridges one authoritative `cobdeck-server` session to
//! a local projection session.
//!
//! The server owns the only terminal grid. `cob-server-client`'s
//! [`AttachedSession`] rebuilds the mirror frame from the attach snapshot (or
//! the supplied resume frame plus replayed deltas) and applies validated
//! deltas; this module republishes that immutable [`Frame`] into the
//! [`SessionHandle`] through [`ProjectionPeer::publish_frame`]. It never parses
//! ANSI, never keeps a second terminal or grid, and never drives delta
//! application itself. Input and control commands from the handle are sent to
//! the server in order, one awaited RPC at a time, so bytes cannot be reordered.
//!
//! The driver task runs on [`crate::runtime::runtime`], not the GPUI executor.
//! It only holds a `Weak<SessionHandle>` so dropping the handle still triggers
//! the projection relay's `Kill` and detaches the remote session instead of
//! being kept alive by the driver.
//!
//! The terminal.view capability routes scrollback, search, range copy and
//! display settings to the owning actor. Older peers keep their original
//! projection behavior. MarkSeen is forwarded as
//! `agent.seen` when the server advertises the `agent` capability and the
//! projected session currently has `finished_unread` latched; otherwise it is
//! a no-op. The cleared latch arrives through the `agent.changed` push.
//!
//! A `Kill` (including the one the projection relay emits when the handle is
//! dropped) detaches the session with `session.detach`, leaving the remote
//! session alive. `ServerSessionControl::close` instead sends `session.close`
//! and stops the driver with [`ServerSessionEnd::Closed`].
//!
//! The latest applied frame, generation and acknowledged sequence are retained
//! in [`ServerSessionControl::resume_state`] so the next desktop wave can
//! reconnect with a fresh client and pass them as [`SessionResume`].
//!
//! When the server advertises the `agent` capability, the driver also consumes
//! `cob-server-client`'s [`AgentWatch`](cob_server_client::AgentWatch) in a
//! separate task. Every complete [`AgentSnapshot`] (the initial baseline and
//! each `agent.changed` push) is folded into the projection `SessionMeta`:
//! status, agent identity, task, exit code, the `finished_unread` latch, the
//! pending interaction queue and the canonical program status records.
//! Snapshots without an agent keep the plain terminal projection and clear
//! agent, pending and program status state. Watch setup failures and watch
//! stream errors only log and degrade to terminal-only updates; they never
//! fail or disconnect the terminal session. After a reconnect, the new watch's
//! baseline restores the complete agent state.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use cob_agent::{
    AgentRef, DEFAULT_AGENT_COLOR, Kind, PendingInteraction as AgentPendingInteraction,
    ProgramRecord, ProgramState, Record, SessionMeta, SessionStatus, resolve_registry,
};
use cob_server_client::{Client, ClientError, SessionUpdate};
use cob_server_protocol::{
    AgentIdentity, AgentSnapshot, AgentStatusDto, CAPABILITY_AGENT, ErrorCode, PendingInteraction,
    ProgramStateDto, ProgramStatusRecord, ProtocolError, SessionAttachParams, SessionEventDto,
    SessionInput,
};
use cob_session::{
    ProjectionCommand, ProjectionPeer, SessionEvent, SessionHandle, spawn_projection,
};
use cob_term_core::Frame;
use tokio::sync::{mpsc, watch};

/// Snapshots buffered between the agent watch task and the session driver.
const AGENT_WATCH_QUEUE: usize = 16;

use crate::layout_store::ServerSessionIdentity;

/// State needed to resume a detached session without a fresh snapshot.
pub(crate) struct SessionResume {
    pub(crate) frame: Frame,
    pub(crate) generation: u64,
    pub(crate) last_acked_seq: u64,
}

impl Clone for SessionResume {
    fn clone(&self) -> Self {
        Self {
            frame: self.frame.clone(),
            generation: self.generation,
            last_acked_seq: self.last_acked_seq,
        }
    }
}

/// Identity of one desktop pane that owns a server-authoritative session.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ServerSessionKey {
    pub(crate) workspace_id: String,
    pub(crate) pane_id: String,
}

/// Runtime record required to re-attach a pane's server session after the
/// client connection or host transport was rebuilt.
#[derive(Clone)]
pub(crate) struct ServerSessionRecord {
    pub(crate) session_id: String,
    pub(crate) label: String,
    pub(crate) resume: Option<SessionResume>,
}

impl ServerSessionRecord {
    /// Build a snapshot-mode runtime record from a persisted layout identity.
    /// Resume state is deliberately never persisted across processes.
    pub(crate) fn from_identity(identity: &ServerSessionIdentity) -> Self {
        Self {
            session_id: identity.session_id.clone(),
            label: identity.label.clone(),
            resume: None,
        }
    }
}

/// Runtime-only registry of server sessions, keyed by workspace and pane.
///
/// Only the session identity is persisted (in `layouts.json`); this registry
/// keeps the runtime resume state across host reconnects and `Space` rebuilds
/// inside one process. After a desktop restart the persisted identity seeds a
/// record with `resume: None` so the pane attaches in snapshot mode.
#[derive(Clone, Default)]
pub(crate) struct ServerSessionRegistry {
    entries: Arc<Mutex<HashMap<ServerSessionKey, ServerSessionRecord>>>,
}

impl ServerSessionRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn get(&self, key: &ServerSessionKey) -> Option<ServerSessionRecord> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .cloned()
    }

    pub(crate) fn put(&self, key: ServerSessionKey, record: ServerSessionRecord) {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, record);
    }

    /// Insert a record only if the key has no runtime entry; a live record
    /// with resume state must win over a stale persisted identity.
    pub(crate) fn put_if_absent(&self, key: ServerSessionKey, record: ServerSessionRecord) {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(key)
            .or_insert(record);
    }

    pub(crate) fn remove(&self, key: &ServerSessionKey) {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(key);
    }

    pub(crate) fn remove_workspace(&self, workspace_id: &str) {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|key, _| key.workspace_id != workspace_id);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

/// The pane's registry handle and the key it owns.
#[derive(Clone)]
pub(crate) struct ServerSessionScope {
    pub(crate) registry: ServerSessionRegistry,
    pub(crate) key: ServerSessionKey,
}

impl ServerSessionScope {
    pub(crate) fn get(&self) -> Option<ServerSessionRecord> {
        self.registry.get(&self.key)
    }

    pub(crate) fn put(&self, record: ServerSessionRecord) {
        self.registry.put(self.key.clone(), record);
    }

    /// Seed the runtime registry from a persisted layout identity without
    /// overwriting a newer runtime record that may still carry resume state.
    pub(crate) fn seed(&self, identity: &ServerSessionIdentity) {
        self.registry.put_if_absent(
            self.key.clone(),
            ServerSessionRecord::from_identity(identity),
        );
    }

    pub(crate) fn remove(&self) {
        self.registry.remove(&self.key);
    }
}

/// Final reason the session driver stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ServerSessionEnd {
    Exited { code: Option<i32> },
    Detached,
    Closed,
    Disconnected(String),
}

struct ControlShared {
    client: Arc<Client>,
    session_id: String,
    resume: Mutex<Option<SessionResume>>,
    closing: AtomicBool,
    attach_not_found: AtomicBool,
    stop_tx: watch::Sender<bool>,
    end_tx: watch::Sender<Option<ServerSessionEnd>>,
}

impl ControlShared {
    fn set_resume(&self, resume: SessionResume) {
        *self
            .resume
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(resume);
    }

    fn finish(&self, end: ServerSessionEnd) {
        if self.end_tx.borrow().is_none() {
            self.end_tx.send_replace(Some(end));
        }
    }
}

/// Control side of one attached server session.
pub(crate) struct ServerSessionControl {
    shared: Arc<ControlShared>,
    end_rx: watch::Receiver<Option<ServerSessionEnd>>,
}

impl ServerSessionControl {
    /// Wait for the driver task to finish and return its final reason.
    ///
    /// Once the driver has ended, later calls return the same result.
    pub(crate) async fn wait(&self) -> ServerSessionEnd {
        let mut end_rx = self.end_rx.clone();
        loop {
            let current = end_rx.borrow_and_update().clone();
            if let Some(end) = current {
                return end;
            }
            if end_rx.changed().await.is_err() {
                return ServerSessionEnd::Disconnected("server session driver stopped".to_string());
            }
        }
    }

    /// Latest resume state applied to the mirror; `None` until a frame is
    /// published (the attach snapshot, replayed frame, or a pushed update).
    pub(crate) fn resume_state(&self) -> Option<SessionResume> {
        self.shared
            .resume
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(SessionResume::clone)
    }

    /// Whether the initial `session.attach` failed with `NotFound`, meaning
    /// the requested server session no longer exists.
    pub(crate) fn attach_not_found(&self) -> bool {
        self.shared.attach_not_found.load(Ordering::SeqCst)
    }

    /// Mark this session as closing before the `session.close` RPC starts.
    ///
    /// A concurrent handle drop/Kill must then end with
    /// [`ServerSessionEnd::Closed`] instead of detaching the session that the
    /// user explicitly asked to close.
    pub(crate) fn mark_closing(&self) {
        self.shared.closing.store(true, Ordering::SeqCst);
    }

    /// Close the authoritative session with `session.close`.
    ///
    /// On success the driver stops and finishes with
    /// [`ServerSessionEnd::Closed`].
    pub(crate) async fn close(&self) -> Result<(), ClientError> {
        if *self.shared.stop_tx.borrow() {
            return Ok(());
        }
        self.shared.closing.store(true, Ordering::SeqCst);
        match self
            .shared
            .client
            .session_close(&self.shared.session_id)
            .await
        {
            Ok(_) => {
                self.shared.stop_tx.send_replace(true);
                Ok(())
            }
            Err(error) => {
                self.shared.closing.store(false, Ordering::SeqCst);
                Err(error)
            }
        }
    }

    /// Resolve one pending server-side interaction through `agent.respond` and
    /// return the authoritative snapshot after the reply is queued.
    ///
    /// The terminal program owns its own interaction UI, so the desktop shell
    /// keeps this as a thin typed API for a future structured consumer. Offline
    /// or closing sessions report the same client errors as other session RPCs.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) async fn respond_interaction(
        &self,
        interaction_id: &str,
        input: SessionInput,
    ) -> Result<AgentSnapshot, ClientError> {
        if self.shared.closing.load(Ordering::SeqCst) || *self.shared.stop_tx.borrow() {
            return Err(ClientError::Closed);
        }
        let session_id = &self.shared.session_id;
        let result = self
            .shared
            .client
            .agent_respond(session_id, interaction_id, input)
            .await?;
        if result.snapshot.session_id.as_str() != session_id.as_str() {
            return Err(ClientError::Protocol(ProtocolError::new(
                ErrorCode::Internal,
                format!(
                    "agent.respond returned session {} for requested {session_id}",
                    result.snapshot.session_id
                ),
            )));
        }
        Ok(result.snapshot)
    }
}

/// Spawn a projection session driven by an already handshaken server client.
///
/// `resume` selects resume mode and supplies the last applied mirror frame;
/// `None` attaches in snapshot mode. The driver task starts on the desktop
/// Tokio runtime and never blocks the caller.
pub(crate) fn spawn_server_session(
    client: Arc<Client>,
    session_id: String,
    label: String,
    resume: Option<SessionResume>,
) -> (Arc<SessionHandle>, ServerSessionControl) {
    let (handle, peer) = spawn_projection(label.clone());
    let handle = Arc::new(handle);
    let handle_weak = Arc::downgrade(&handle);

    let (stop_tx, stop_rx) = watch::channel(false);
    let (end_tx, end_rx) = watch::channel::<Option<ServerSessionEnd>>(None);
    let shared = Arc::new(ControlShared {
        client,
        session_id: session_id.clone(),
        resume: Mutex::new(None),
        closing: AtomicBool::new(false),
        attach_not_found: AtomicBool::new(false),
        stop_tx,
        end_tx,
    });
    let control = ServerSessionControl {
        shared: shared.clone(),
        end_rx,
    };

    crate::runtime::runtime().spawn(run_driver(
        shared,
        handle_weak,
        peer,
        session_id,
        label,
        resume,
        stop_rx,
    ));
    (handle, control)
}

async fn run_driver(
    shared: Arc<ControlShared>,
    handle: Weak<SessionHandle>,
    mut peer: ProjectionPeer,
    session_id: String,
    label: String,
    resume: Option<SessionResume>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let end = drive(
        &shared,
        &handle,
        &mut peer,
        &session_id,
        &label,
        resume,
        &mut stop_rx,
    )
    .await;
    shared.finish(end);
}

/// Live agent watch owned by one session driver.
///
/// Dropping the handle signals the watch task to stop, so ending the driver by
/// any path (exit, detach, close or disconnect) tears the watch down too.
struct AgentWatchSession {
    snapshots: mpsc::Receiver<AgentSnapshot>,
    stop: watch::Sender<bool>,
}

impl Drop for AgentWatchSession {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}

/// Whether the handshaken server advertises the `agent` capability.
fn supports_agent(shared: &ControlShared) -> bool {
    shared
        .client
        .welcome()
        .capabilities
        .iter()
        .any(|capability| capability == CAPABILITY_AGENT)
}

/// Start the non-blocking agent watch for an attached session.
///
/// Servers without the `agent` capability keep the plain terminal projection
/// and receive no `agent.*` request.
fn start_agent_watch(
    shared: &Arc<ControlShared>,
    session_id: &str,
    label: &str,
) -> Option<AgentWatchSession> {
    let supported = supports_agent(shared);
    if !supported {
        log::debug!(
            "server session {session_id} ({label}) has no agent capability; keeping terminal projection"
        );
        return None;
    }

    let (snapshots_tx, snapshots) = mpsc::channel(AGENT_WATCH_QUEUE);
    let (stop, stop_rx) = watch::channel(false);
    crate::runtime::runtime().spawn(run_agent_watch(
        Arc::clone(&shared.client),
        session_id.to_string(),
        label.to_string(),
        snapshots_tx,
        stop_rx,
    ));
    Some(AgentWatchSession { snapshots, stop })
}

/// Forward the baseline and every accepted `agent.changed` snapshot to the
/// session driver until the driver ends, the connection closes or the stream
/// fails. Failures only log: the terminal session is owned by `session.*`.
async fn run_agent_watch(
    client: Arc<Client>,
    session_id: String,
    label: String,
    snapshots: mpsc::Sender<AgentSnapshot>,
    mut stop: watch::Receiver<bool>,
) {
    let mut watch = tokio::select! {
        _ = stop.changed() => return,
        result = client.watch_agent(&session_id) => match result {
            Ok(watch) => watch,
            Err(error) => {
                log::warn!(
                    "server session {session_id} ({label}) agent watch unavailable; keeping terminal projection: {error}"
                );
                return;
            }
        },
    };

    let mut next = Some(watch.snapshot().clone());
    loop {
        let snapshot = match next.take() {
            Some(snapshot) => snapshot,
            None => tokio::select! {
                _ = stop.changed() => return,
                result = watch.recv() => match result {
                    Ok(snapshot) => snapshot,
                    Err(error) => {
                        log::warn!(
                            "server session {session_id} ({label}) agent watch stopped; keeping last projection: {error}"
                        );
                        return;
                    }
                },
            },
        };
        if snapshots.send(snapshot).await.is_err() {
            return;
        }
    }
}

/// Wait for the next agent snapshot, or stay pending when the watch is absent.
async fn next_agent_snapshot(watch: &mut Option<AgentWatchSession>) -> Option<AgentSnapshot> {
    match watch {
        Some(watch) => watch.snapshots.recv().await,
        None => std::future::pending().await,
    }
}

/// Fold one complete authoritative snapshot into the projection metadata.
///
/// `title` and `cwd` remain owned by terminal `session.event` handling; a
/// snapshot without an agent keeps the plain terminal projection and clears
/// agent, pending and program status state.
fn apply_agent_snapshot(meta: &mut SessionMeta, snapshot: AgentSnapshot) {
    meta.status = agent_status(snapshot.status);
    meta.task = snapshot.task;
    meta.finished_unread = snapshot.finished_unread;
    if let Some(exit_code) = snapshot.exit_code {
        meta.exit_code = Some(exit_code);
    }
    match snapshot.agent {
        Some(identity) => {
            meta.agent = Some(agent_ref(&identity));
            meta.pending_interactions = snapshot
                .pending
                .iter()
                .map(project_pending_interaction)
                .collect();
            meta.program_status = snapshot
                .program_status
                .iter()
                .map(project_program_record)
                .collect();
        }
        None => {
            meta.agent = None;
            meta.pending_interactions.clear();
            meta.program_status.clear();
        }
    }
}

fn agent_status(status: AgentStatusDto) -> SessionStatus {
    match status {
        AgentStatusDto::Starting => SessionStatus::Starting,
        AgentStatusDto::Unknown => SessionStatus::Unknown,
        AgentStatusDto::Working => SessionStatus::Working,
        AgentStatusDto::Thinking => SessionStatus::Thinking,
        AgentStatusDto::Waiting => SessionStatus::Waiting,
        AgentStatusDto::Blocked => SessionStatus::Blocked,
        AgentStatusDto::Idle => SessionStatus::Idle,
        AgentStatusDto::Exited => SessionStatus::Exited,
        AgentStatusDto::Error => SessionStatus::Error,
    }
}

fn agent_ref(identity: &AgentIdentity) -> AgentRef {
    let mut agent = match resolve_registry(&[], &[])
        .into_iter()
        .find(|agent| agent.definition.id == identity.id)
    {
        Some(registered) => registered.agent_ref(),
        None => AgentRef::new(
            identity.id.clone(),
            identity.name.clone().unwrap_or_else(|| identity.id.clone()),
            identity.id.clone(),
            DEFAULT_AGENT_COLOR,
        ),
    };
    if let Some(name) = &identity.name {
        agent.name = name.clone();
    }
    agent.version = identity.version.clone();
    agent
}

fn project_pending_interaction(pending: &PendingInteraction) -> AgentPendingInteraction {
    AgentPendingInteraction {
        id: pending.id.clone(),
        kind: interaction_kind(&pending.kind),
        progress: None,
        app: None,
        title: None,
        msg: Some(pending.prompt.clone()),
    }
}

fn interaction_kind(kind: &str) -> Option<Kind> {
    match kind {
        "permission" => Some(Kind::Permission),
        "question" => Some(Kind::Question),
        "auth" => Some(Kind::Auth),
        _ => None,
    }
}

fn program_state(state: ProgramStateDto) -> ProgramState {
    match state {
        ProgramStateDto::Idle => ProgramState::Idle,
        ProgramStateDto::Working => ProgramState::Working,
        ProgramStateDto::Done => ProgramState::Done,
        ProgramStateDto::Blocked => ProgramState::Blocked,
        ProgramStateDto::Error => ProgramState::Error,
    }
}

fn project_program_record(record: &ProgramStatusRecord) -> ProgramRecord {
    ProgramRecord {
        id: record.id.clone(),
        record: Record {
            state: program_state(record.state),
            kind: record.kind.as_deref().and_then(interaction_kind),
            progress: record.progress,
            app: record.app.clone(),
            title: record.title.clone(),
            msg: record.msg.clone(),
        },
    }
}

enum Step {
    Update(Result<SessionUpdate, ClientError>),
    Command(Option<ProjectionCommand>),
    Agent(Option<AgentSnapshot>),
    Stop,
}

async fn drive(
    shared: &Arc<ControlShared>,
    handle: &Weak<SessionHandle>,
    peer: &mut ProjectionPeer,
    session_id: &str,
    label: &str,
    resume: Option<SessionResume>,
    stop_rx: &mut watch::Receiver<bool>,
) -> ServerSessionEnd {
    let params = match &resume {
        Some(state) => SessionAttachParams {
            session_id: session_id.to_string(),
            last_acked_seq: Some(state.last_acked_seq),
            generation: Some(state.generation),
        },
        None => SessionAttachParams {
            session_id: session_id.to_string(),
            last_acked_seq: None,
            generation: None,
        },
    };
    let current = resume.as_ref().map(|state| state.frame.clone());
    let mut attached = match shared.client.attach_session(&params, current).await {
        Ok(attached) => attached,
        Err(error) => {
            if matches!(
                &error,
                ClientError::Protocol(protocol)
                    if protocol.code == cob_server_protocol::ErrorCode::NotFound
            ) {
                shared.attach_not_found.store(true, Ordering::SeqCst);
            }
            return disconnected(peer, session_id, label, error);
        }
    };

    let initial = attached.initial_info();
    if let Some(handle) = handle.upgrade() {
        if let Some(cwd) = &initial.cwd {
            handle.report_cwd(PathBuf::from(cwd));
        }
        if !initial.title.is_empty() {
            peer.initialize_title(initial.title.clone());
        }
    }
    let initial_frame = attached.frame().clone();
    peer.publish_frame(initial_frame.clone());
    shared.set_resume(SessionResume {
        frame: initial_frame,
        generation: attached.generation(),
        last_acked_seq: attached.seq(),
    });
    let mut agent_watch = start_agent_watch(shared, session_id, label);

    loop {
        let step = tokio::select! {
            result = attached.recv() => Step::Update(result),
            command = peer.commands.recv() => Step::Command(command),
            snapshot = next_agent_snapshot(&mut agent_watch) => Step::Agent(snapshot),
            _ = stop_rx.changed() => Step::Stop,
        };
        match step {
            Step::Stop => return ServerSessionEnd::Closed,
            Step::Agent(Some(snapshot)) => {
                if let Some(handle) = handle.upgrade() {
                    let mut meta = (*handle.meta()).clone();
                    apply_agent_snapshot(&mut meta, snapshot);
                    peer.publish_meta(meta);
                }
            }
            Step::Agent(None) => {
                log::debug!(
                    "server session {session_id} ({label}) agent watch closed; keeping last projection"
                );
                agent_watch = None;
            }
            Step::Update(Ok(SessionUpdate::Event(event))) => match event {
                SessionEventDto::Exited { code } => {
                    if let Some(handle) = handle.upgrade() {
                        let mut meta = (*handle.meta()).clone();
                        meta.status = SessionStatus::Exited;
                        meta.exit_code = code;
                        peer.publish_meta(meta);
                    }
                    peer.exit(code);
                    return ServerSessionEnd::Exited { code };
                }
                SessionEventDto::Error { message } => {
                    peer.emit_event(SessionEvent::Error(message));
                }
                SessionEventDto::Clipboard { text } => {
                    peer.emit_event(SessionEvent::Clipboard(text));
                }
                SessionEventDto::Bell => peer.emit_event(SessionEvent::Bell),
                SessionEventDto::Activity {
                    running_processes,
                    observed,
                } => {
                    if let Some(handle) = handle.upgrade() {
                        handle.observe_process_activity(cob_session::ProcessActivity {
                            running_processes,
                            observed,
                        });
                    }
                }
                SessionEventDto::Meta { title, cwd } => {
                    if let Some(handle) = handle.upgrade() {
                        let mut meta = (*handle.meta()).clone();
                        meta.title = Some(title);
                        if let Some(cwd) = cwd {
                            handle.report_cwd(PathBuf::from(cwd));
                        }
                        peer.publish_meta(meta);
                    }
                }
            },
            // Both `Delta { seq }` and a future snapshot-resync update carry
            // a freshly applied mirror frame; treat every non-event update the
            // same way so a parallel client change needs no edits here.
            Step::Update(Ok(_update)) => {
                let frame = attached.frame().clone();
                peer.publish_frame(frame.clone());
                shared.set_resume(SessionResume {
                    frame,
                    generation: attached.generation(),
                    last_acked_seq: attached.seq(),
                });
                let seq = attached.seq();
                match shared.client.session_ack(session_id, seq).await {
                    Ok(_) => {}
                    Err(error) => {
                        if let Some(end) = rpc_end(peer, session_id, label, error) {
                            return end;
                        }
                    }
                }
            }
            Step::Update(Err(error)) => {
                return disconnected(peer, session_id, label, error);
            }
            Step::Command(Some(command)) => {
                if let Some(end) =
                    handle_command(shared, handle, peer, session_id, label, command, stop_rx).await
                {
                    return end;
                }
            }
            Step::Command(None) => {
                if shared.closing.load(Ordering::SeqCst) || *stop_rx.borrow() {
                    return ServerSessionEnd::Closed;
                }
                match shared.client.session_detach(session_id).await {
                    Ok(_) => return ServerSessionEnd::Detached,
                    Err(error) => {
                        if let Some(end) = rpc_end(peer, session_id, label, error) {
                            return end;
                        }
                        return ServerSessionEnd::Detached;
                    }
                }
            }
        }
    }
}

async fn handle_command(
    shared: &Arc<ControlShared>,
    handle: &Weak<SessionHandle>,
    peer: &ProjectionPeer,
    session_id: &str,
    label: &str,
    command: ProjectionCommand,
    stop_rx: &watch::Receiver<bool>,
) -> Option<ServerSessionEnd> {
    let client = &shared.client;
    match command {
        ProjectionCommand::Write(bytes) => {
            send_input(client, peer, session_id, label, SessionInput::bytes(&bytes)).await
        }
        ProjectionCommand::WritePointer(bytes) => {
            send_input(
                client,
                peer,
                session_id,
                label,
                SessionInput::pointer(&bytes),
            )
            .await
        }
        ProjectionCommand::WriteText(text) => {
            send_input(client, peer, session_id, label, SessionInput::text(text)).await
        }
        ProjectionCommand::Paste(text) => {
            send_input(client, peer, session_id, label, SessionInput::paste(text)).await
        }
        ProjectionCommand::Resize { cols, rows, .. } => {
            if cols == 0 || rows == 0 {
                return None;
            }
            match client.session_resize(session_id, cols, rows).await {
                Ok(_) => None,
                Err(error) => rpc_end(peer, session_id, label, error),
            }
        }
        ProjectionCommand::SetPalette(palette) => {
            match client.session_set_palette(session_id, palette.into()).await {
                Ok(_) => None,
                Err(error) => rpc_end(peer, session_id, label, error),
            }
        }
        ProjectionCommand::MarkSeen => {
            let finished_unread = handle
                .upgrade()
                .is_some_and(|handle| handle.meta().finished_unread);
            if !finished_unread || !supports_agent(shared) {
                return None;
            }
            match client.agent_seen(session_id).await {
                Ok(()) => None,
                Err(error) => rpc_end(peer, session_id, label, error),
            }
        }
        ProjectionCommand::Kill => {
            if shared.closing.load(Ordering::SeqCst) || *stop_rx.borrow() {
                return Some(ServerSessionEnd::Closed);
            }
            match client.session_detach(session_id).await {
                Ok(_) => Some(ServerSessionEnd::Detached),
                Err(error) => match rpc_end(peer, session_id, label, error) {
                    Some(end) => Some(end),
                    None => Some(ServerSessionEnd::Detached),
                },
            }
        }
        ProjectionCommand::SetAgent { .. } | ProjectionCommand::SetVisible(_) => None,
        other => {
            use cob_server_protocol::{
                CAPABILITY_TERMINAL_VIEW, TerminalViewAction as Action, TerminalViewResult as Reply,
            };
            if !client
                .welcome()
                .capabilities
                .iter()
                .any(|cap| cap == CAPABILITY_TERMINAL_VIEW)
            {
                return None;
            }
            let action = match other {
                ProjectionCommand::Scroll(delta) => Action::Scroll { delta },
                ProjectionCommand::ScrollToBottom => Action::ScrollTo { offset: 0 },
                ProjectionCommand::ScrollTo(offset) => Action::ScrollTo { offset },
                ProjectionCommand::Search { query, limit } => Action::Search { query, limit },
                ProjectionCommand::CopyRange(range) => Action::CopyRange {
                    start: range.start,
                    end: range.end,
                },
                ProjectionCommand::Focus(focused) => Action::Focus { focused },
                ProjectionCommand::SetCellSize { width, height } => {
                    Action::CellSize { width, height }
                }
                ProjectionCommand::SetLineTimestamps(enabled) => Action::LineTimestamps { enabled },
                ProjectionCommand::SetFrameInterval(interval) => Action::FrameInterval {
                    millis: interval.as_millis() as u64,
                },
                ProjectionCommand::HoldPty(held) => Action::HoldPty { held },
                ProjectionCommand::HoldResize(held) => Action::HoldResize { held },
                _ => unreachable!("handled above"),
            };
            match client.terminal_view(session_id, action).await {
                Ok(Reply::Search {
                    query,
                    generation,
                    matches,
                }) => {
                    peer.publish_search(cob_session::SearchSnapshot {
                        query,
                        generation,
                        matches: matches
                            .into_iter()
                            .map(|m| cob_term_core::SearchMatch {
                                line: m.line,
                                start_col: m.start_col,
                                end_line: m.end_line,
                                end_col: m.end_col,
                            })
                            .collect(),
                    });
                }
                Ok(Reply::Copy { text: Some(text) }) => {
                    peer.emit_event(SessionEvent::Clipboard(text))
                }
                Ok(_) => {}
                Err(error) => return rpc_end(peer, session_id, label, error),
            }
            None
        }
    }
}

async fn send_input(
    client: &Client,
    peer: &ProjectionPeer,
    session_id: &str,
    label: &str,
    input: SessionInput,
) -> Option<ServerSessionEnd> {
    match client.session_input(session_id, input).await {
        Ok(_) => None,
        Err(error) => rpc_end(peer, session_id, label, error),
    }
}

/// Classify one failed RPC: a closed connection ends the session, while any
/// other error is logged and the loop continues.
fn rpc_end(
    peer: &ProjectionPeer,
    session_id: &str,
    label: &str,
    error: ClientError,
) -> Option<ServerSessionEnd> {
    match error {
        ClientError::Closed => Some(disconnected(peer, session_id, label, ClientError::Closed)),
        error => {
            log::warn!("server session {session_id} ({label}) request failed: {error}");
            None
        }
    }
}

fn disconnected(
    peer: &ProjectionPeer,
    session_id: &str,
    label: &str,
    error: ClientError,
) -> ServerSessionEnd {
    let message = error.to_string();
    log::warn!("server session {session_id} ({label}) disconnected: {message}");
    peer.emit_event(SessionEvent::Error(message.clone()));
    ServerSessionEnd::Disconnected(message)
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::collections::HashMap;
    use std::time::Duration;

    use cob_server_client::ClientIdentity;
    use cob_server_protocol::{
        AgentChangedEnvelope, AgentRespondParams, AgentSnapshotParams, CAPABILITY_AGENT,
        ClientMessage, ErrorCode, METHOD_AGENT_RESPOND, METHOD_AGENT_SEEN, METHOD_AGENT_SNAPSHOT,
        METHOD_SESSION_ACK, METHOD_SESSION_ATTACH, METHOD_SESSION_CLOSE, METHOD_SESSION_CREATE,
        METHOD_SESSION_DETACH, METHOD_SESSION_INPUT, METHOD_SESSION_RESIZE,
        METHOD_SESSION_SET_PALETTE, PROTOCOL_VERSION, PlatformInfo, ProtocolError, ServerMessage,
        SessionAckParams, SessionAttachMode, SessionAttachResult, SessionCloseParams,
        SessionCreateResult, SessionDetachParams, SessionEventDto, SessionEventEnvelope,
        SessionInfo, SessionInput, SessionInputParams, SessionResizeParams,
        SessionSetPaletteParams, TOPIC_AGENT_CHANGED, TOPIC_SESSION_EVENT, TOPIC_TERMINAL_DELTA,
        TerminalDeltaEnvelope, TerminalFrame, TerminalFrameDelta, TerminalPalette, decode, encode,
    };
    use cob_term_core::{CellData, Frame, FrameData, FrameDelta, Palette};
    use serde_json::Value;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};
    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;

    pub(crate) const SESSION_ID: &str = "s-1";
    pub(crate) const LABEL: &str = "remote";
    pub(crate) const TIMEOUT: Duration = Duration::from_secs(5);

    /// Scripted answers for the `agent.*` RPCs of [`start_server_with_agent`].
    #[derive(Clone, Debug, Default)]
    pub(crate) struct AgentScript {
        /// Baseline `agent.snapshot` result as JSON.
        pub(crate) snapshot: Option<Value>,
        /// Successful `agent.respond` result (`AgentRespondResult`) as JSON.
        pub(crate) respond: Option<Value>,
        /// Successful `agent.seen` result (`OperationResult`) as JSON.
        pub(crate) seen: Option<Value>,
    }

    impl AgentScript {
        pub(crate) fn snapshot(snapshot: Value) -> Self {
            Self {
                snapshot: Some(snapshot),
                respond: None,
                seen: None,
            }
        }

        pub(crate) fn with_respond(mut self, respond: Value) -> Self {
            self.respond = Some(respond);
            self
        }

        pub(crate) fn with_seen(mut self, seen: Value) -> Self {
            self.seen = Some(seen);
            self
        }
    }

    pub(crate) fn session_info(session_id: &str) -> SessionInfo {
        SessionInfo {
            session_id: session_id.to_string(),
            label: "bash".to_string(),
            title: "bash".to_string(),
            cwd: Some("/srv".to_string()),
            shell_pid: Some(4242),
            cols: 4,
            rows: 2,
            running: true,
            exit_code: None,
            created_at: 1_700_000_000,
            attached: true,
            last_active_at: 1_700_000_100,
            detached_since: None,
        }
    }

    pub(crate) fn session_frame_data(generation: u64) -> FrameData {
        FrameData {
            cols: 4,
            rows: 2,
            cells: vec![CellData::default(); 8],
            wrapped_rows: vec![false; 2],
            cursor: Default::default(),
            display_offset: 0,
            history_size: 0,
            modes: Default::default(),
            generation,
            hyperlinks: Vec::new(),
            row_timestamps: Vec::new(),
        }
    }

    pub(crate) fn session_frame(cells: &[(usize, char)], generation: u64) -> Frame {
        let mut data = session_frame_data(generation);
        for (index, ch) in cells {
            data.cells[*index].ch = *ch;
        }
        data.into_frame()
    }

    pub(crate) fn delta_between(before: &Frame, after: &Frame) -> TerminalFrameDelta {
        TerminalFrameDelta::from(FrameDelta::diff(before, after).expect("same dimensions"))
    }

    pub(crate) fn snapshot_attach_result(
        session_id: &str,
        frame: Frame,
        seq: u64,
        generation: u64,
    ) -> SessionAttachResult {
        SessionAttachResult {
            session: session_info(session_id),
            mode: SessionAttachMode::Snapshot,
            snapshot: Some(TerminalFrame::from(frame)),
            seq,
            generation,
            deltas: Vec::new(),
        }
    }

    pub(crate) fn assert_frame_eq(actual: &Frame, expected: &Frame) {
        assert_eq!(
            FrameData::from_frame(actual),
            FrameData::from_frame(expected)
        );
    }

    pub(crate) fn delta_message(event_seq: u64, envelope: &TerminalDeltaEnvelope) -> ServerMessage {
        ServerMessage::Event {
            topic: TOPIC_TERMINAL_DELTA.to_string(),
            seq: event_seq,
            payload: serde_json::to_value(envelope).expect("serialize delta envelope"),
        }
    }

    pub(crate) fn event_message(
        event_seq: u64,
        session_id: &str,
        event: SessionEventDto,
    ) -> ServerMessage {
        let envelope = SessionEventEnvelope {
            session_id: session_id.to_string(),
            event,
        };
        ServerMessage::Event {
            topic: TOPIC_SESSION_EVENT.to_string(),
            seq: event_seq,
            payload: serde_json::to_value(envelope).expect("serialize event envelope"),
        }
    }

    /// Build an `AgentSnapshot` from JSON so protocol additions with serde
    /// defaults never need a struct literal in these tests.
    pub(crate) fn agent_snapshot(value: Value) -> AgentSnapshot {
        serde_json::from_value(value).expect("valid agent snapshot")
    }

    pub(crate) fn agent_changed_message(snapshot: &AgentSnapshot) -> ServerMessage {
        let envelope = AgentChangedEnvelope {
            session_id: snapshot.session_id.clone(),
            seq: snapshot.seq,
            snapshot: snapshot.clone(),
        };
        ServerMessage::Event {
            topic: TOPIC_AGENT_CHANGED.to_string(),
            seq: snapshot.seq,
            payload: serde_json::to_value(envelope).expect("serialize agent changed envelope"),
        }
    }

    async fn read_wire<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Option<Vec<u8>> {
        let mut frame = Vec::new();
        let read = reader.read_until(b'\n', &mut frame).await.ok()?;
        if read == 0 {
            return None;
        }
        if frame.last() == Some(&b'\n') {
            frame.pop();
        }
        if frame.last() == Some(&b'\r') {
            frame.pop();
        }
        Some(frame)
    }

    async fn send_wire<W: AsyncWriteExt + Unpin>(writer: &mut W, message: &ServerMessage) {
        let mut bytes = encode(message).expect("encode server message");
        bytes.push(b'\n');
        writer.write_all(&bytes).await.expect("write wire");
        writer.flush().await.expect("flush wire");
    }

    pub(crate) struct TestServer {
        outgoing: mpsc::UnboundedSender<ServerMessage>,
        requests: mpsc::UnboundedReceiver<(String, Value)>,
        reader_task: JoinHandle<()>,
        writer_task: JoinHandle<()>,
    }

    impl TestServer {
        pub(crate) fn push(&self, message: ServerMessage) {
            self.outgoing.send(message).expect("server writer alive");
        }

        /// Close the client side cleanly with a server `Goodbye`, so the
        /// attached session driver observes `ClientError::Closed`.
        pub(crate) fn disconnect(&self) {
            self.outgoing
                .send(ServerMessage::Goodbye)
                .expect("server writer alive");
        }

        pub(crate) fn try_next_request(
            &mut self,
        ) -> Result<(String, Value), mpsc::error::TryRecvError> {
            self.requests.try_recv()
        }

        pub(crate) async fn next_request(&mut self) -> (String, Value) {
            tokio::time::timeout(TIMEOUT, self.requests.recv())
                .await
                .expect("request timed out")
                .expect("request channel closed")
        }

        pub(crate) async fn expect_request(&mut self, method: &str) -> Value {
            let (actual, params) = self.next_request().await;
            assert_eq!(actual, method, "unexpected request params: {params}");
            params
        }

        pub(crate) async fn finish(self) {
            drop(self.outgoing);
            tokio::time::timeout(TIMEOUT, async move {
                let _ = self.reader_task.await;
                let _ = self.writer_task.await;
            })
            .await
            .expect("server tasks did not stop");
        }
    }

    /// Start a minimal scripted server that handshakes, records every request,
    /// replies from the script's `attach_result`/`errors`, and forwards pushed
    /// messages from [`TestServer::push`].
    pub(crate) async fn start_server(
        attach_result: SessionAttachResult,
        errors: HashMap<String, ProtocolError>,
    ) -> (Client, TestServer) {
        start_server_with_create(None, attach_result, errors).await
    }

    /// Like [`start_server`], with an optional explicit `session.create`
    /// result. When omitted, the attach result's session info answers create.
    pub(crate) async fn start_server_with_create(
        create_session: Option<SessionInfo>,
        attach_result: SessionAttachResult,
        errors: HashMap<String, ProtocolError>,
    ) -> (Client, TestServer) {
        start_server_scripted(
            create_session,
            Vec::new(),
            attach_result,
            errors,
            None,
            HashMap::new(),
        )
        .await
    }

    /// Like [`start_server_with_create`], but consumes `attach_script` for
    /// the first `session.attach` calls before falling back to `attach_result`.
    pub(crate) async fn start_server_with_attach_script(
        create_session: Option<SessionInfo>,
        attach_script: Vec<Result<SessionAttachResult, ProtocolError>>,
        attach_result: SessionAttachResult,
        errors: HashMap<String, ProtocolError>,
    ) -> (Client, TestServer) {
        start_server_scripted(
            create_session,
            attach_script,
            attach_result,
            errors,
            None,
            HashMap::new(),
        )
        .await
    }

    /// Start a scripted server that advertises the `agent` capability and
    /// answers `agent.snapshot`/`agent.respond` from `agent_script`.
    pub(crate) async fn start_server_with_agent(
        attach_result: SessionAttachResult,
        errors: HashMap<String, ProtocolError>,
        agent_script: AgentScript,
    ) -> (Client, TestServer) {
        start_server_scripted(
            None,
            Vec::new(),
            attach_result,
            errors,
            Some(agent_script),
            HashMap::new(),
        )
        .await
    }

    /// Serve fixed workspace and tree replies alongside the terminal script.
    pub(crate) async fn start_server_with_responses(
        attach_result: SessionAttachResult,
        responses: HashMap<String, Value>,
        errors: HashMap<String, ProtocolError>,
    ) -> (Client, TestServer) {
        start_server_scripted(None, Vec::new(), attach_result, errors, None, responses).await
    }

    async fn start_server_scripted(
        create_session: Option<SessionInfo>,
        attach_script: Vec<Result<SessionAttachResult, ProtocolError>>,
        attach_result: SessionAttachResult,
        errors: HashMap<String, ProtocolError>,
        agent_script: Option<AgentScript>,
        responses: HashMap<String, Value>,
    ) -> (Client, TestServer) {
        let create_session = create_session.unwrap_or_else(|| attach_result.session.clone());
        let (client_side, server_side) = duplex(256 * 1024);
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerMessage>();
        let (request_tx, request_rx) = mpsc::unbounded_channel::<(String, Value)>();
        let (read_half, write_half) = tokio::io::split(server_side);

        let mut capabilities = vec!["session".to_string(), "terminal".to_string()];
        if agent_script.is_some() {
            capabilities.push(CAPABILITY_AGENT.to_string());
        }

        let writer_task = tokio::spawn(async move {
            let mut writer = write_half;
            while let Some(message) = out_rx.recv().await {
                send_wire(&mut writer, &message).await;
            }
        });

        let errors = Arc::new(errors);
        let attach_script = Arc::new(Mutex::new(std::collections::VecDeque::from(attach_script)));
        let attach_result = Arc::new(attach_result);
        let reader_out = out_tx.clone();
        let reader_task = tokio::spawn(async move {
            let mut reader = BufReader::new(read_half);
            let hello = read_wire(&mut reader).await.expect("hello frame");
            match decode::<ClientMessage>(&hello).expect("decode hello") {
                ClientMessage::Hello {
                    protocol_version, ..
                } => assert_eq!(protocol_version, PROTOCOL_VERSION),
                other => panic!("expected Hello, got {other:?}"),
            }
            let _ = reader_out.send(ServerMessage::Welcome {
                protocol_version: PROTOCOL_VERSION,
                server_version: "0.2.4".to_string(),
                platform: PlatformInfo {
                    os: "linux".to_string(),
                    arch: "x86_64".to_string(),
                },
                capabilities,
                heartbeat_interval_ms: 15_000,
            });

            while let Some(frame) = read_wire(&mut reader).await {
                match decode::<ClientMessage>(&frame).expect("decode client message") {
                    ClientMessage::Request { id, method, params } => {
                        let _ = request_tx.send((method.clone(), params));
                        let unknown_method = || {
                            ProtocolError::new(
                                ErrorCode::UnknownMethod,
                                format!("unknown method {method}"),
                            )
                        };
                        let reply = if let Some(error) = errors.get(&method) {
                            ServerMessage::response_err(id, error.clone())
                        } else if let Some(value) = responses.get(&method) {
                            ServerMessage::response_ok(id, value.clone())
                        } else {
                            match method.as_str() {
                                METHOD_SESSION_CREATE => ServerMessage::response_ok(
                                    id,
                                    serde_json::to_value(SessionCreateResult {
                                        session: create_session.clone(),
                                    })
                                    .expect("serialize create result"),
                                ),
                                METHOD_SESSION_ATTACH => {
                                    let scripted = attach_script
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                                        .pop_front();
                                    match scripted {
                                        Some(Ok(result)) => ServerMessage::response_ok(
                                            id,
                                            serde_json::to_value(result)
                                                .expect("serialize attach result"),
                                        ),
                                        Some(Err(error)) => ServerMessage::response_err(id, error),
                                        None => ServerMessage::response_ok(
                                            id,
                                            serde_json::to_value(attach_result.as_ref())
                                                .expect("serialize attach result"),
                                        ),
                                    }
                                }
                                METHOD_SESSION_INPUT
                                | METHOD_SESSION_RESIZE
                                | METHOD_SESSION_ACK
                                | METHOD_SESSION_SET_PALETTE
                                | METHOD_SESSION_DETACH
                                | METHOD_SESSION_CLOSE => {
                                    ServerMessage::response_ok(
                                        id,
                                        serde_json::to_value(
                                            cob_server_protocol::OperationResult::ok(),
                                        )
                                        .expect("serialize operation result"),
                                    )
                                }
                                METHOD_AGENT_SNAPSHOT => match agent_script
                                    .as_ref()
                                    .and_then(|script| script.snapshot.as_ref())
                                {
                                    Some(snapshot) => {
                                        ServerMessage::response_ok(id, snapshot.clone())
                                    }
                                    None => ServerMessage::response_err(id, unknown_method()),
                                },
                                METHOD_AGENT_RESPOND => match agent_script
                                    .as_ref()
                                    .and_then(|script| script.respond.as_ref())
                                {
                                    Some(result) => ServerMessage::response_ok(id, result.clone()),
                                    None => ServerMessage::response_err(id, unknown_method()),
                                },
                                METHOD_AGENT_SEEN => match agent_script
                                    .as_ref()
                                    .and_then(|script| script.seen.as_ref())
                                {
                                    Some(result) => ServerMessage::response_ok(id, result.clone()),
                                    None => ServerMessage::response_err(id, unknown_method()),
                                },
                                _ => ServerMessage::response_err(id, unknown_method()),
                            }
                        };
                        let _ = reader_out.send(reply);
                    }
                    ClientMessage::Ping { id } => {
                        let _ = reader_out.send(ServerMessage::Pong { id });
                    }
                    ClientMessage::Pong { .. } | ClientMessage::Cancel { .. } => {}
                    ClientMessage::Goodbye => break,
                    ClientMessage::Hello { .. } => panic!("duplicate hello"),
                }
            }
        });

        let (client, _welcome) = Client::connect(client_side, ClientIdentity::default())
            .await
            .expect("connect client");
        let server = TestServer {
            outgoing: out_tx,
            requests: request_rx,
            reader_task,
            writer_task,
        };
        (client, server)
    }

    pub(crate) async fn wait_frame(handle: &SessionHandle) -> Arc<Frame> {
        tokio::time::timeout(TIMEOUT, handle.wake().recv())
            .await
            .expect("frame wake timed out")
            .expect("frame wake channel closed");
        handle.frames().take().expect("published frame available")
    }

    pub(crate) async fn next_event(handle: &SessionHandle) -> SessionEvent {
        tokio::time::timeout(TIMEOUT, handle.events().recv())
            .await
            .expect("event timed out")
            .expect("event channel closed")
    }

    pub(crate) async fn wait_end(control: &ServerSessionControl) -> ServerSessionEnd {
        tokio::time::timeout(TIMEOUT, control.wait())
            .await
            .expect("session end timed out")
    }

    pub(crate) async fn expect_attach_params(server: &mut TestServer) -> SessionAttachParams {
        let params = server.expect_request(METHOD_SESSION_ATTACH).await;
        serde_json::from_value(params).expect("attach params")
    }

    pub(crate) async fn expect_agent_snapshot_request(
        server: &mut TestServer,
    ) -> AgentSnapshotParams {
        let params = server.expect_request(METHOD_AGENT_SNAPSHOT).await;
        serde_json::from_value(params).expect("agent.snapshot params")
    }

    pub(crate) async fn expect_meta_event(handle: &SessionHandle) -> Arc<SessionMeta> {
        match next_event(handle).await {
            SessionEvent::Meta => handle.meta(),
            other => panic!("expected Meta event, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn snapshot_attach_publishes_frames_acks_delta_and_maps_events() {
        let frame0 = session_frame(&[], 10);
        let frame1 = session_frame(&[(0, 'A')], 11);
        let delta = delta_between(&frame0, &frame1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 5, 3);
        let (client, mut server) = start_server(attach_result, HashMap::new()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        assert_eq!(handle.label(), LABEL);

        let params = expect_attach_params(&mut server).await;
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(params.last_acked_seq, None);
        assert_eq!(params.generation, None);

        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);
        let state = control.resume_state().expect("resume state after attach");
        assert_eq!(state.generation, 3);
        assert_eq!(state.last_acked_seq, 5);
        assert_frame_eq(&state.frame, &frame0);

        server.push(delta_message(
            90,
            &TerminalDeltaEnvelope {
                session_id: SESSION_ID.to_string(),
                generation: 3,
                seq: 6,
                delta,
            },
        ));
        let params = server.expect_request(METHOD_SESSION_ACK).await;
        let ack: SessionAckParams = serde_json::from_value(params).expect("ack params");
        assert_eq!(ack.session_id, SESSION_ID);
        assert_eq!(ack.seq, 6);
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame1);
        let state = control.resume_state().expect("resume state after delta");
        assert_eq!(state.generation, 3);
        assert_eq!(state.last_acked_seq, 6);
        assert_frame_eq(&state.frame, &frame1);

        server.push(event_message(91, SESSION_ID, SessionEventDto::Bell));
        server.push(event_message(
            92,
            SESSION_ID,
            SessionEventDto::Clipboard {
                text: "copied".to_string(),
            },
        ));
        server.push(event_message(
            93,
            SESSION_ID,
            SessionEventDto::Error {
                message: "boom".to_string(),
            },
        ));
        server.push(event_message(
            94,
            SESSION_ID,
            SessionEventDto::Meta {
                title: "build".to_string(),
                cwd: Some("/work".to_string()),
            },
        ));

        match next_event(&handle).await {
            SessionEvent::Bell => {}
            other => panic!("expected Bell, got {other:?}"),
        }
        match next_event(&handle).await {
            SessionEvent::Clipboard(text) => assert_eq!(text, "copied"),
            other => panic!("expected Clipboard, got {other:?}"),
        }
        match next_event(&handle).await {
            SessionEvent::Error(message) => assert_eq!(message, "boom"),
            other => panic!("expected Error, got {other:?}"),
        }
        match next_event(&handle).await {
            SessionEvent::Meta => {}
            other => panic!("expected Meta, got {other:?}"),
        }
        assert_eq!(handle.meta().title.as_deref(), Some("build"));
        assert_eq!(handle.current_dir(), Some(PathBuf::from("/work")));
        assert_eq!(
            control.resume_state().expect("state").last_acked_seq,
            6,
            "events must not advance or acknowledge the delta sequence"
        );
        assert!(server.try_next_request().is_err());

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resume_attach_replays_deltas_and_acks_the_next_push() {
        let base = session_frame(&[], 20);
        let replayed_one = session_frame(&[(1, 'R')], 21);
        let replayed_two = session_frame(&[(1, 'R'), (2, 'E')], 22);
        let pushed = session_frame(&[(1, 'R'), (2, 'E'), (3, 'S')], 23);
        let result = SessionAttachResult {
            session: session_info(SESSION_ID),
            mode: SessionAttachMode::Resume,
            snapshot: None,
            seq: 8,
            generation: 4,
            deltas: vec![
                TerminalDeltaEnvelope {
                    session_id: SESSION_ID.to_string(),
                    generation: 4,
                    seq: 7,
                    delta: delta_between(&base, &replayed_one),
                },
                TerminalDeltaEnvelope {
                    session_id: SESSION_ID.to_string(),
                    generation: 4,
                    seq: 8,
                    delta: delta_between(&replayed_one, &replayed_two),
                },
            ],
        };
        let push = TerminalDeltaEnvelope {
            session_id: SESSION_ID.to_string(),
            generation: 4,
            seq: 9,
            delta: delta_between(&replayed_two, &pushed),
        };

        let (client, mut server) = start_server(result, HashMap::new()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            Some(SessionResume {
                frame: base,
                generation: 4,
                last_acked_seq: 6,
            }),
        );

        let params = expect_attach_params(&mut server).await;
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(params.last_acked_seq, Some(6));
        assert_eq!(params.generation, Some(4));

        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &replayed_two);
        let state = control.resume_state().expect("resume state after replay");
        assert_eq!(state.generation, 4);
        assert_eq!(state.last_acked_seq, 8);
        assert_frame_eq(&state.frame, &replayed_two);
        assert!(server.try_next_request().is_err());

        server.push(delta_message(12, &push));
        let params = server.expect_request(METHOD_SESSION_ACK).await;
        let ack: SessionAckParams = serde_json::from_value(params).expect("ack params");
        assert_eq!(ack.session_id, SESSION_ID);
        assert_eq!(ack.seq, 9);
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &pushed);
        assert_eq!(control.resume_state().expect("state").last_acked_seq, 9);

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn outbound_commands_map_to_ordered_server_rpcs() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 1, 1);
        let (client, mut server) = start_server(attach_result, HashMap::new()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        let params = expect_attach_params(&mut server).await;
        assert_eq!(params.session_id, SESSION_ID);
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);

        let palette = Palette::default();
        handle.write(b"a");
        handle.write(b"b");
        handle.write_text("t");
        handle.paste("p");
        handle.write_pointer(b"q");
        handle.resize(0, 24);
        handle.resize(80, 0);
        handle.resize(0, 0);
        handle.resize(100, 30);
        handle.set_palette(palette);

        for expected in [
            SessionInput::bytes(b"a"),
            SessionInput::bytes(b"b"),
            SessionInput::text("t"),
            SessionInput::paste("p"),
            SessionInput::pointer(b"q"),
        ] {
            let params = server.expect_request(METHOD_SESSION_INPUT).await;
            let params: SessionInputParams =
                serde_json::from_value(params).expect("session.input params");
            assert_eq!(params.session_id, SESSION_ID);
            assert_eq!(params.input, expected);
        }

        let params = server.expect_request(METHOD_SESSION_RESIZE).await;
        let params: SessionResizeParams =
            serde_json::from_value(params).expect("session.resize params");
        assert_eq!(
            (params.session_id.as_str(), params.cols, params.rows),
            (SESSION_ID, 100, 30)
        );

        let params = server.expect_request(METHOD_SESSION_SET_PALETTE).await;
        let params: SessionSetPaletteParams =
            serde_json::from_value(params).expect("session.set_palette params");
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(params.palette, TerminalPalette::from(palette));
        assert!(
            server.try_next_request().is_err(),
            "zero-size resizes must not send session.resize"
        );

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_the_handle_detaches_instead_of_closing() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 1, 1);
        let (client, mut server) = start_server(attach_result, HashMap::new()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);

        drop(handle);
        let params = server.expect_request(METHOD_SESSION_DETACH).await;
        let params: SessionDetachParams =
            serde_json::from_value(params).expect("session.detach params");
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(wait_end(&control).await, ServerSessionEnd::Detached);
        assert_eq!(wait_end(&control).await, ServerSessionEnd::Detached);
        assert!(
            server.try_next_request().is_err(),
            "detach must not be followed by session.close"
        );

        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_sends_session_close_and_ends_closed() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 1, 1);
        let (client, mut server) = start_server(attach_result, HashMap::new()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);

        control.close().await.expect("close succeeds");
        let params = server.expect_request(METHOD_SESSION_CLOSE).await;
        let params: SessionCloseParams =
            serde_json::from_value(params).expect("session.close params");
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(wait_end(&control).await, ServerSessionEnd::Closed);
        assert_eq!(wait_end(&control).await, ServerSessionEnd::Closed);
        assert!(
            server.try_next_request().is_err(),
            "close must not detach after closing"
        );

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn exited_event_updates_meta_and_ends_with_exit_code() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 1, 1);
        let (client, mut server) = start_server(attach_result, HashMap::new()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);

        server.push(event_message(
            50,
            SESSION_ID,
            SessionEventDto::Exited { code: Some(7) },
        ));
        assert_eq!(
            wait_end(&control).await,
            ServerSessionEnd::Exited { code: Some(7) }
        );

        let meta = handle.meta();
        assert_eq!(meta.status, SessionStatus::Exited);
        assert_eq!(meta.exit_code, Some(7));

        let mut saw_meta = false;
        let exited = loop {
            match next_event(&handle).await {
                SessionEvent::Meta => saw_meta = true,
                SessionEvent::Exited { code } => break code,
                other => panic!("unexpected event: {other:?}"),
            }
        };
        assert!(saw_meta, "exited event publishes updated meta first");
        assert_eq!(exited, Some(7));

        let state = control.resume_state().expect("resume state");
        assert_eq!(
            state.last_acked_seq, 1,
            "events must not advance the delta sequence"
        );
        assert_frame_eq(&state.frame, &frame0);
        assert!(
            server.try_next_request().is_err(),
            "events must not send requests"
        );

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn attach_failure_reports_error_and_ends_disconnected() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 1, 1);
        let mut errors = HashMap::new();
        errors.insert(
            METHOD_SESSION_ATTACH.to_string(),
            ProtocolError::new(ErrorCode::NotFound, "no such session"),
        );
        let (client, mut server) = start_server(attach_result, errors).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );

        let params = expect_attach_params(&mut server).await;
        assert_eq!(params.session_id, SESSION_ID);
        let end = wait_end(&control).await;
        let message = match end {
            ServerSessionEnd::Disconnected(message) => message,
            other => panic!("expected Disconnected, got {other:?}"),
        };
        assert!(control.attach_not_found());
        assert!(message.contains("no such session"), "{message}");
        match next_event(&handle).await {
            SessionEvent::Error(event_message) => assert_eq!(event_message, message),
            other => panic!("expected Error event, got {other:?}"),
        }
        assert!(control.resume_state().is_none());
        assert!(handle.frames().peek().is_none());

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[test]
    fn agent_status_dto_maps_every_variant() {
        for (dto, expected) in [
            (AgentStatusDto::Starting, SessionStatus::Starting),
            (AgentStatusDto::Unknown, SessionStatus::Unknown),
            (AgentStatusDto::Working, SessionStatus::Working),
            (AgentStatusDto::Thinking, SessionStatus::Thinking),
            (AgentStatusDto::Waiting, SessionStatus::Waiting),
            (AgentStatusDto::Blocked, SessionStatus::Blocked),
            (AgentStatusDto::Idle, SessionStatus::Idle),
            (AgentStatusDto::Exited, SessionStatus::Exited),
            (AgentStatusDto::Error, SessionStatus::Error),
        ] {
            assert_eq!(agent_status(dto), expected);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn agent_baseline_maps_to_projection_meta() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 3, 2);
        let baseline = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 4,
            "status": "blocked",
            "agent": { "id": "claude", "name": "Claude Remote", "version": "2.1.0" },
            "title": "agent title",
            "task": "run cargo test",
            "cwd": "/srv/app",
            "exit_code": 3,
            "running": true,
            "finished_unread": true,
            "pending": [
                { "id": "p-1", "kind": "permission", "prompt": "Allow edit?", "created_seq": 4 },
                { "id": "p-2", "kind": "question", "prompt": "Which file?", "created_seq": 5 },
                { "id": "p-3", "kind": "auth", "prompt": "Unlock?", "created_seq": 6 },
                { "id": "p-4", "kind": "other", "prompt": "Other?", "created_seq": 7 }
            ],
            "program_status": [
                {
                    "id": "",
                    "state": "blocked",
                    "kind": "permission",
                    "progress": 80,
                    "app": "claude",
                    "title": "Root task",
                    "msg": "Allow edit?"
                },
                {
                    "id": "us-east/push",
                    "state": "working",
                    "kind": "question",
                    "progress": 40,
                    "app": "deploy",
                    "title": "US East",
                    "msg": "Pushing image"
                },
                {
                    "id": "task/child",
                    "state": "done",
                    "kind": "other"
                }
            ]
        });
        let (client, mut server) = start_server_with_agent(
            attach_result,
            HashMap::new(),
            AgentScript::snapshot(baseline),
        )
        .await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );

        let params = expect_attach_params(&mut server).await;
        assert_eq!(params.session_id, SESSION_ID);
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);
        let params = expect_agent_snapshot_request(&mut server).await;
        assert_eq!(params.session_id, SESSION_ID);

        let meta = expect_meta_event(&handle).await;
        assert_eq!(meta.status, SessionStatus::Blocked);
        assert_eq!(meta.task.as_deref(), Some("run cargo test"));
        assert_eq!(meta.exit_code, Some(3));
        assert_eq!(
            meta.title.as_deref(),
            Some("bash"),
            "the agent snapshot must preserve the title from session.attach"
        );
        assert_eq!(
            handle.current_dir(),
            Some(std::path::PathBuf::from("/srv")),
            "the agent snapshot must preserve the cwd from session.attach"
        );
        assert_eq!(
            meta.agent,
            Some(AgentRef {
                id: "claude".to_string(),
                name: "Claude Remote".to_string(),
                command: "claude".to_string(),
                color: "#d97757".to_string(),
                version: Some("2.1.0".to_string()),
            })
        );
        let pending = &meta.pending_interactions;
        assert_eq!(pending.len(), 4);
        assert_eq!(
            pending
                .iter()
                .map(|pending| pending.id.as_str())
                .collect::<Vec<_>>(),
            ["p-1", "p-2", "p-3", "p-4"]
        );
        assert_eq!(
            pending
                .iter()
                .map(|pending| pending.kind)
                .collect::<Vec<_>>(),
            [
                Some(Kind::Permission),
                Some(Kind::Question),
                Some(Kind::Auth),
                None
            ]
        );
        for (pending, prompt) in
            pending
                .iter()
                .zip(["Allow edit?", "Which file?", "Unlock?", "Other?"])
        {
            assert_eq!(pending.msg.as_deref(), Some(prompt));
            assert_eq!(pending.progress, None);
            assert_eq!(pending.app, None);
            assert_eq!(pending.title, None);
        }
        assert!(meta.finished_unread);
        let program = &meta.program_status;
        assert_eq!(program.len(), 3);
        assert_eq!(
            program
                .iter()
                .map(|record| record.id.as_str())
                .collect::<Vec<_>>(),
            ["", "us-east/push", "task/child"]
        );
        assert_eq!(
            program
                .iter()
                .map(|record| record.record.state)
                .collect::<Vec<_>>(),
            [
                ProgramState::Blocked,
                ProgramState::Working,
                ProgramState::Done
            ]
        );
        assert_eq!(
            program
                .iter()
                .map(|record| record.record.kind)
                .collect::<Vec<_>>(),
            [Some(Kind::Permission), Some(Kind::Question), None]
        );
        assert_eq!(
            (
                program[0].record.progress,
                program[0].record.app.as_deref(),
                program[0].record.title.as_deref(),
                program[0].record.msg.as_deref(),
            ),
            (
                Some(80),
                Some("claude"),
                Some("Root task"),
                Some("Allow edit?"),
            )
        );
        assert_eq!(
            (
                program[1].record.progress,
                program[1].record.app.as_deref(),
                program[1].record.title.as_deref(),
                program[1].record.msg.as_deref(),
            ),
            (
                Some(40),
                Some("deploy"),
                Some("US East"),
                Some("Pushing image"),
            )
        );
        assert_eq!(
            (
                program[2].record.progress,
                program[2].record.app.as_deref(),
                program[2].record.title.as_deref(),
                program[2].record.msg.as_deref(),
            ),
            (None, None, None, None)
        );

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn agent_changed_push_updates_meta_and_emits_event() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 1, 1);
        let baseline = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 1,
            "status": "working",
            "agent": { "id": "claude", "version": "2.0.0" },
            "task": "old task",
            "running": true,
            "pending": [
                { "id": "old-1", "kind": "permission", "prompt": "Old?", "created_seq": 1 }
            ]
        });
        let (client, mut server) = start_server_with_agent(
            attach_result,
            HashMap::new(),
            AgentScript::snapshot(baseline),
        )
        .await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        wait_frame(&handle).await;
        expect_agent_snapshot_request(&mut server).await;
        let meta = expect_meta_event(&handle).await;
        assert_eq!(meta.status, SessionStatus::Working);
        assert_eq!(
            meta.agent.as_ref().map(|agent| agent.id.as_str()),
            Some("claude")
        );
        assert_eq!(meta.pending_interactions.len(), 1);

        server.push(event_message(
            2,
            SESSION_ID,
            SessionEventDto::Meta {
                title: "shell title".to_string(),
                cwd: Some("/work".to_string()),
            },
        ));
        let meta = expect_meta_event(&handle).await;
        assert_eq!(meta.title.as_deref(), Some("shell title"));
        assert_eq!(handle.current_dir(), Some(PathBuf::from("/work")));

        let changed = agent_snapshot(serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 2,
            "status": "blocked",
            "agent": { "id": "codex", "version": "0.9.0" },
            "title": "ignored agent title",
            "task": "new task",
            "exit_code": 0,
            "running": false,
            "pending": [
                { "id": "q-1", "kind": "question", "prompt": "Continue?", "created_seq": 2 },
                { "id": "q-2", "kind": "auth", "prompt": "Sign in?", "created_seq": 2 }
            ]
        }));
        server.push(agent_changed_message(&changed));
        let meta = expect_meta_event(&handle).await;
        assert_eq!(meta.status, SessionStatus::Blocked);
        assert_eq!(meta.task.as_deref(), Some("new task"));
        assert_eq!(meta.exit_code, Some(0));
        assert_eq!(
            meta.title.as_deref(),
            Some("shell title"),
            "the snapshot title must not override the terminal title"
        );
        assert_eq!(
            meta.agent,
            Some(AgentRef {
                id: "codex".to_string(),
                name: "Codex".to_string(),
                command: "codex".to_string(),
                color: "#9ae6b4".to_string(),
                version: Some("0.9.0".to_string()),
            })
        );
        assert_eq!(meta.pending_interactions.len(), 2);
        assert_eq!(meta.pending_interactions[0].id, "q-1");
        assert_eq!(meta.pending_interactions[0].kind, Some(Kind::Question));
        assert_eq!(
            meta.pending_interactions[0].msg.as_deref(),
            Some("Continue?")
        );
        assert_eq!(meta.pending_interactions[1].id, "q-2");
        assert_eq!(meta.pending_interactions[1].kind, Some(Kind::Auth));
        assert_eq!(
            meta.pending_interactions[1].msg.as_deref(),
            Some("Sign in?")
        );

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn non_agent_snapshot_clears_agent_and_pending() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 1, 1);
        let baseline = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 1,
            "status": "working",
            "agent": { "id": "mystery" },
            "task": "explore",
            "running": true,
            "finished_unread": true,
            "pending": [
                { "id": "p-1", "kind": "permission", "prompt": "Allow?", "created_seq": 1 }
            ],
            "program_status": [
                { "id": "", "state": "blocked", "kind": "permission", "progress": 25 }
            ]
        });
        let (client, mut server) = start_server_with_agent(
            attach_result,
            HashMap::new(),
            AgentScript::snapshot(baseline),
        )
        .await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        wait_frame(&handle).await;
        expect_agent_snapshot_request(&mut server).await;
        let meta = expect_meta_event(&handle).await;
        assert_eq!(
            meta.agent,
            Some(AgentRef {
                id: "mystery".to_string(),
                name: "mystery".to_string(),
                command: "mystery".to_string(),
                color: DEFAULT_AGENT_COLOR.to_string(),
                version: None,
            })
        );
        assert_eq!(meta.pending_interactions.len(), 1);
        assert_eq!(meta.program_status.len(), 1);
        assert!(meta.finished_unread);

        let plain = agent_snapshot(serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 2,
            "status": "idle",
            "running": true,
            "pending": [
                { "id": "orphan", "kind": "question", "prompt": "No agent?", "created_seq": 2 }
            ],
            "program_status": [
                { "id": "orphan", "state": "blocked", "kind": "question" }
            ]
        }));
        server.push(agent_changed_message(&plain));
        let meta = expect_meta_event(&handle).await;
        assert_eq!(meta.status, SessionStatus::Idle);
        assert_eq!(meta.task, None);
        assert_eq!(meta.agent, None);
        assert!(
            meta.pending_interactions.is_empty(),
            "a snapshot without an agent keeps the terminal projection"
        );
        assert!(
            meta.program_status.is_empty(),
            "a snapshot without an agent clears program status records"
        );
        assert!(!meta.finished_unread);

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[test]
    fn program_state_dto_maps_every_variant() {
        for (dto, expected) in [
            (ProgramStateDto::Idle, ProgramState::Idle),
            (ProgramStateDto::Working, ProgramState::Working),
            (ProgramStateDto::Done, ProgramState::Done),
            (ProgramStateDto::Blocked, ProgramState::Blocked),
            (ProgramStateDto::Error, ProgramState::Error),
        ] {
            assert_eq!(program_state(dto), expected);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mark_seen_forwards_agent_seen_and_push_clears_finished_unread() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 1, 1);
        let baseline = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 1,
            "status": "idle",
            "agent": { "id": "claude", "version": "2.1.0" },
            "task": "finished task",
            "running": true,
            "finished_unread": true
        });
        let cleared = agent_snapshot(serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 2,
            "status": "idle",
            "agent": { "id": "claude", "version": "2.1.0" },
            "task": "finished task",
            "running": true,
            "finished_unread": false
        }));
        let script = AgentScript::snapshot(baseline).with_seen(serde_json::json!({ "ok": true }));
        let (client, mut server) =
            start_server_with_agent(attach_result, HashMap::new(), script).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        wait_frame(&handle).await;
        expect_agent_snapshot_request(&mut server).await;
        let meta = expect_meta_event(&handle).await;
        assert!(meta.finished_unread);

        handle.mark_seen();
        let params = server.expect_request(METHOD_AGENT_SEEN).await;
        let params: AgentSnapshotParams =
            serde_json::from_value(params).expect("agent.seen params");
        assert_eq!(params.session_id, SESSION_ID);
        assert!(
            handle.meta().finished_unread,
            "the projection latch clears only when the server push arrives"
        );

        server.push(agent_changed_message(&cleared));
        let meta = expect_meta_event(&handle).await;
        assert!(!meta.finished_unread);
        assert_eq!(meta.task.as_deref(), Some("finished task"));

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mark_seen_without_finished_unread_does_not_send_agent_seen() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 1, 1);
        let baseline = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 1,
            "status": "idle",
            "agent": { "id": "claude", "version": "2.1.0" },
            "running": true,
            "finished_unread": false
        });
        let script = AgentScript::snapshot(baseline).with_seen(serde_json::json!({ "ok": true }));
        let (client, mut server) =
            start_server_with_agent(attach_result, HashMap::new(), script).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        wait_frame(&handle).await;
        expect_agent_snapshot_request(&mut server).await;
        let meta = expect_meta_event(&handle).await;
        assert!(!meta.finished_unread);

        handle.mark_seen();
        // The ordered follow-up input RPC proves no agent.seen was sent first.
        handle.write(b"x");
        let params = server.expect_request(METHOD_SESSION_INPUT).await;
        let params: SessionInputParams = serde_json::from_value(params).expect("session.input");
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(params.input, SessionInput::bytes(b"x"));

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mark_seen_without_agent_capability_does_not_send_agent_seen() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 1, 1);
        // A server without the `agent` capability never answers agent.* RPCs.
        let (client, mut server) = start_server(attach_result, HashMap::new()).await;
        let (handle, peer) = spawn_projection(LABEL.to_string());
        let handle = Arc::new(handle);
        let mut meta = (*handle.meta()).clone();
        meta.finished_unread = true;
        peer.publish_meta(meta);
        assert!(handle.meta().finished_unread);

        let (stop_tx, stop_rx) = watch::channel(false);
        let (end_tx, _end_rx) = watch::channel(None::<ServerSessionEnd>);
        let shared = Arc::new(ControlShared {
            client: Arc::new(client),
            session_id: SESSION_ID.to_string(),
            resume: Mutex::new(None),
            closing: AtomicBool::new(false),
            attach_not_found: AtomicBool::new(false),
            stop_tx,
            end_tx,
        });
        let end = handle_command(
            &shared,
            &Arc::downgrade(&handle),
            &peer,
            SESSION_ID,
            LABEL,
            ProjectionCommand::MarkSeen,
            &stop_rx,
        )
        .await;
        assert!(end.is_none());

        // A follow-up RPC on the same client proves no agent.seen was queued.
        shared
            .client
            .session_detach(SESSION_ID)
            .await
            .expect("detach");
        server.expect_request(METHOD_SESSION_DETACH).await;

        drop(shared);
        drop(handle);
        drop(peer);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn missing_agent_snapshot_degrades_without_failing_session() {
        let frame0 = session_frame(&[], 1);
        let frame1 = session_frame(&[(0, 'A')], 2);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 1, 1);
        let mut errors = HashMap::new();
        errors.insert(
            METHOD_AGENT_SNAPSHOT.to_string(),
            ProtocolError::new(ErrorCode::UnknownMethod, "unknown method agent.snapshot"),
        );
        let (client, mut server) =
            start_server_with_agent(attach_result, errors, AgentScript::default()).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);
        let params = expect_agent_snapshot_request(&mut server).await;
        assert_eq!(params.session_id, SESSION_ID);

        let delta = delta_between(&frame0, &frame1);
        server.push(delta_message(
            10,
            &TerminalDeltaEnvelope {
                session_id: SESSION_ID.to_string(),
                generation: 1,
                seq: 2,
                delta,
            },
        ));
        let params = server.expect_request(METHOD_SESSION_ACK).await;
        let ack: SessionAckParams = serde_json::from_value(params).expect("ack params");
        assert_eq!(ack.session_id, SESSION_ID);
        assert_eq!(ack.seq, 2);
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame1);

        server.push(event_message(11, SESSION_ID, SessionEventDto::Bell));
        match next_event(&handle).await {
            SessionEvent::Bell => {}
            other => panic!("expected Bell, got {other:?}"),
        }
        let meta = handle.meta();
        assert_eq!(meta.status, SessionStatus::Starting);
        assert_eq!(meta.agent, None);
        assert!(meta.pending_interactions.is_empty());

        drop(handle);
        let params = server.expect_request(METHOD_SESSION_DETACH).await;
        let params: SessionDetachParams =
            serde_json::from_value(params).expect("session.detach params");
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(wait_end(&control).await, ServerSessionEnd::Detached);
        assert!(
            server.try_next_request().is_err(),
            "an unavailable agent watch must not be retried"
        );
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn malformed_agent_push_degrades_without_failing_session() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 1, 1);
        let baseline = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 1,
            "status": "working",
            "agent": { "id": "claude", "version": "2.1.0" },
            "task": "work",
            "running": true
        });
        let (client, mut server) = start_server_with_agent(
            attach_result,
            HashMap::new(),
            AgentScript::snapshot(baseline),
        )
        .await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        wait_frame(&handle).await;
        expect_agent_snapshot_request(&mut server).await;
        let meta = expect_meta_event(&handle).await;
        assert_eq!(meta.status, SessionStatus::Working);

        server.push(ServerMessage::Event {
            topic: TOPIC_AGENT_CHANGED.to_string(),
            seq: 2,
            payload: serde_json::json!({ "not": "an envelope" }),
        });
        let valid = agent_snapshot(serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 3,
            "status": "blocked",
            "agent": { "id": "claude", "version": "2.1.0" },
            "task": "should be ignored",
            "running": true
        }));
        server.push(agent_changed_message(&valid));
        server.push(event_message(12, SESSION_ID, SessionEventDto::Bell));
        match next_event(&handle).await {
            SessionEvent::Bell => {}
            other => panic!("expected Bell, got {other:?}"),
        }
        let meta = handle.meta();
        assert_eq!(meta.status, SessionStatus::Working);
        assert_eq!(meta.task.as_deref(), Some("work"));

        let frame1 = session_frame(&[(0, 'B')], 2);
        let delta = delta_between(&frame0, &frame1);
        server.push(delta_message(
            13,
            &TerminalDeltaEnvelope {
                session_id: SESSION_ID.to_string(),
                generation: 1,
                seq: 2,
                delta,
            },
        ));
        let params = server.expect_request(METHOD_SESSION_ACK).await;
        let ack: SessionAckParams = serde_json::from_value(params).expect("ack params");
        assert_eq!(ack.seq, 2);
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame1);

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resume_watch_baseline_restores_agent_and_pending() {
        let frame0 = session_frame(&[(0, 'A')], 10);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0.clone(), 7, 3);
        let baseline = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 5,
            "status": "blocked",
            "agent": { "id": "claude", "name": "Claude Remote", "version": "2.1.0" },
            "task": "first task",
            "running": true,
            "pending": [
                { "id": "p-1", "kind": "permission", "prompt": "Allow edit?", "created_seq": 5 }
            ]
        });
        let (client, mut server) = start_server_with_agent(
            attach_result,
            HashMap::new(),
            AgentScript::snapshot(baseline),
        )
        .await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);
        expect_agent_snapshot_request(&mut server).await;
        let meta = expect_meta_event(&handle).await;
        assert_eq!(
            meta.agent.as_ref().map(|agent| agent.id.as_str()),
            Some("claude")
        );
        assert_eq!(meta.pending_interactions.len(), 1);
        let resume = control.resume_state().expect("resume state");
        assert_eq!((resume.generation, resume.last_acked_seq), (3, 7));

        server.disconnect();
        assert!(matches!(
            wait_end(&control).await,
            ServerSessionEnd::Disconnected(_)
        ));
        drop(handle);
        drop(control);
        server.finish().await;

        let resumed_attach = SessionAttachResult {
            session: session_info(SESSION_ID),
            mode: SessionAttachMode::Resume,
            snapshot: None,
            seq: 7,
            generation: 3,
            deltas: Vec::new(),
        };
        let recovered = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 11,
            "status": "waiting",
            "agent": { "id": "codex", "version": "0.9.0" },
            "task": "recovered task",
            "running": true,
            "pending": [
                { "id": "q-1", "kind": "question", "prompt": "Continue?", "created_seq": 11 },
                { "id": "q-2", "kind": "auth", "prompt": "Sign in?", "created_seq": 12 }
            ]
        });
        let (client, mut server) = start_server_with_agent(
            resumed_attach,
            HashMap::new(),
            AgentScript::snapshot(recovered),
        )
        .await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            Some(resume),
        );
        let params = expect_attach_params(&mut server).await;
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(params.last_acked_seq, Some(7));
        assert_eq!(params.generation, Some(3));
        let frame = wait_frame(&handle).await;
        assert_frame_eq(&frame, &frame0);
        expect_agent_snapshot_request(&mut server).await;

        let meta = expect_meta_event(&handle).await;
        assert_eq!(meta.status, SessionStatus::Waiting);
        assert_eq!(meta.task.as_deref(), Some("recovered task"));
        assert_eq!(
            meta.agent,
            Some(AgentRef {
                id: "codex".to_string(),
                name: "Codex".to_string(),
                command: "codex".to_string(),
                color: "#9ae6b4".to_string(),
                version: Some("0.9.0".to_string()),
            })
        );
        assert_eq!(
            meta.pending_interactions
                .iter()
                .map(|pending| pending.id.as_str())
                .collect::<Vec<_>>(),
            ["q-1", "q-2"]
        );
        assert_eq!(meta.pending_interactions[0].kind, Some(Kind::Question));
        assert_eq!(
            meta.pending_interactions[0].msg.as_deref(),
            Some("Continue?")
        );
        assert_eq!(meta.pending_interactions[1].kind, Some(Kind::Auth));

        let changed = agent_snapshot(serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 12,
            "status": "working",
            "agent": { "id": "codex", "version": "0.9.0" },
            "task": "recovered task",
            "running": true
        }));
        server.push(agent_changed_message(&changed));
        let meta = expect_meta_event(&handle).await;
        assert_eq!(meta.status, SessionStatus::Working);
        assert!(meta.pending_interactions.is_empty());

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn respond_interaction_sends_request_and_returns_snapshot() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 1, 1);
        let baseline = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 1,
            "status": "blocked",
            "agent": { "id": "claude", "version": "2.1.0" },
            "task": "await approval",
            "running": true,
            "pending": [
                { "id": "p-1", "kind": "permission", "prompt": "Allow edit?", "created_seq": 1 }
            ]
        });
        let after = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 2,
            "status": "working",
            "agent": { "id": "claude", "version": "2.1.0" },
            "task": "continue",
            "running": true
        });
        let script = AgentScript::snapshot(baseline)
            .with_respond(serde_json::json!({ "snapshot": after.clone() }));
        let (client, mut server) =
            start_server_with_agent(attach_result, HashMap::new(), script).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        wait_frame(&handle).await;
        expect_agent_snapshot_request(&mut server).await;
        let meta = expect_meta_event(&handle).await;
        assert_eq!(meta.status, SessionStatus::Blocked);
        assert_eq!(meta.pending_interactions.len(), 1);

        let snapshot = control
            .respond_interaction("p-1", SessionInput::text("always"))
            .await
            .expect("agent.respond succeeds");
        let params = server.expect_request(METHOD_AGENT_RESPOND).await;
        let params: AgentRespondParams =
            serde_json::from_value(params).expect("agent.respond params");
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(params.interaction_id, "p-1");
        assert_eq!(params.input, SessionInput::text("always"));
        assert_eq!(snapshot, agent_snapshot(after));

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn respond_interaction_passes_through_server_errors() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 1, 1);
        let baseline = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 1,
            "status": "blocked",
            "agent": { "id": "claude" },
            "running": true,
            "pending": [
                { "id": "p-1", "kind": "permission", "prompt": "Allow?", "created_seq": 1 }
            ]
        });
        let mut errors = HashMap::new();
        errors.insert(
            METHOD_AGENT_RESPOND.to_string(),
            ProtocolError::new(ErrorCode::NotFound, "interaction not found: p-9"),
        );
        let (client, mut server) =
            start_server_with_agent(attach_result, errors, AgentScript::snapshot(baseline)).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        wait_frame(&handle).await;
        expect_agent_snapshot_request(&mut server).await;
        expect_meta_event(&handle).await;

        let error = control
            .respond_interaction("p-9", SessionInput::text("no"))
            .await
            .expect_err("server errors are returned unchanged");
        match error {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::NotFound);
                assert!(
                    error.message.contains("interaction not found: p-9"),
                    "{}",
                    error.message
                );
            }
            other => panic!("expected protocol error, got {other:?}"),
        }
        let params = server.expect_request(METHOD_AGENT_RESPOND).await;
        let params: AgentRespondParams =
            serde_json::from_value(params).expect("agent.respond params");
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(params.interaction_id, "p-9");
        assert_eq!(params.input, SessionInput::text("no"));

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn respond_interaction_rejects_mismatched_snapshot_session() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 1, 1);
        let baseline = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 1,
            "status": "idle",
            "running": true
        });
        let mismatched = serde_json::json!({
            "snapshot": {
                "session_id": "other-session",
                "seq": 2,
                "status": "idle",
                "running": true
            }
        });
        let script = AgentScript::snapshot(baseline).with_respond(mismatched);
        let (client, mut server) =
            start_server_with_agent(attach_result, HashMap::new(), script).await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        wait_frame(&handle).await;
        expect_agent_snapshot_request(&mut server).await;
        expect_meta_event(&handle).await;

        let error = control
            .respond_interaction("p-1", SessionInput::text("yes"))
            .await
            .expect_err("a mismatched snapshot session is a protocol error");
        match error {
            ClientError::Protocol(error) => {
                assert_eq!(error.code, ErrorCode::Internal);
                assert!(error.message.contains("other-session"), "{}", error.message);
            }
            other => panic!("expected protocol error, got {other:?}"),
        }
        let params = server.expect_request(METHOD_AGENT_RESPOND).await;
        let params: AgentRespondParams =
            serde_json::from_value(params).expect("agent.respond params");
        assert_eq!(params.interaction_id, "p-1");

        drop(handle);
        drop(control);
        server.finish().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn respond_interaction_rejects_closing_and_closed_sessions() {
        let frame0 = session_frame(&[], 1);
        let attach_result = snapshot_attach_result(SESSION_ID, frame0, 1, 1);
        let baseline = serde_json::json!({
            "session_id": SESSION_ID,
            "seq": 1,
            "status": "blocked",
            "agent": { "id": "claude" },
            "running": true,
            "pending": [
                { "id": "p-1", "kind": "permission", "prompt": "Allow?", "created_seq": 1 }
            ]
        });
        let (client, mut server) = start_server_with_agent(
            attach_result,
            HashMap::new(),
            AgentScript::snapshot(baseline),
        )
        .await;
        let (handle, control) = spawn_server_session(
            Arc::new(client),
            SESSION_ID.to_string(),
            LABEL.to_string(),
            None,
        );
        expect_attach_params(&mut server).await;
        wait_frame(&handle).await;
        expect_agent_snapshot_request(&mut server).await;
        expect_meta_event(&handle).await;

        control.mark_closing();
        let error = control
            .respond_interaction("p-1", SessionInput::text("yes"))
            .await
            .expect_err("a closing session cannot respond");
        assert!(matches!(error, ClientError::Closed), "got {error:?}");
        assert!(
            server.try_next_request().is_err(),
            "a closing session must not send agent.respond"
        );

        control.close().await.expect("close succeeds");
        let params = server.expect_request(METHOD_SESSION_CLOSE).await;
        let params: SessionCloseParams =
            serde_json::from_value(params).expect("session.close params");
        assert_eq!(params.session_id, SESSION_ID);
        assert_eq!(wait_end(&control).await, ServerSessionEnd::Closed);
        let error = control
            .respond_interaction("p-1", SessionInput::text("yes"))
            .await
            .expect_err("a closed session cannot respond");
        assert!(matches!(error, ClientError::Closed), "got {error:?}");
        assert!(
            server.try_next_request().is_err(),
            "a closed session must not send agent.respond"
        );

        drop(handle);
        drop(control);
        server.finish().await;
    }
}
