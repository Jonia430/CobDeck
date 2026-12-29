//! Typed client API for authoritative terminal sessions.
//!
//! Thin wrappers over the `session.*` and `terminal.snapshot` RPCs plus
//! [`AttachedSession`], a typed consumer of the `terminal.snapshot`,
//! `terminal.delta` and `session.event` pushes addressed to one attached
//! session. The mirror frame is rebuilt only from snapshots (attach, resume
//! base, or pushed resync), applied deltas, and never parses ANSI or creates a
//! terminal.

use cob_server_protocol::{
    ErrorCode, METHOD_SESSION_ACK, METHOD_SESSION_ATTACH, METHOD_SESSION_CLOSE,
    METHOD_SESSION_CREATE, METHOD_SESSION_DETACH, METHOD_SESSION_INPUT, METHOD_SESSION_LIST,
    METHOD_SESSION_RESIZE, METHOD_SESSION_SET_PALETTE, METHOD_TERMINAL_SNAPSHOT, OperationResult,
    ProtocolError, SessionAckParams, SessionAttachMode, SessionAttachParams, SessionAttachResult,
    SessionCloseParams, SessionCreateParams, SessionCreateResult, SessionDetachParams,
    SessionEventDto, SessionEventEnvelope, SessionInput, SessionInputParams, SessionListResult,
    SessionResizeParams, SessionSetPaletteParams, TOPIC_SESSION_EVENT, TOPIC_TERMINAL_DELTA,
    TOPIC_TERMINAL_SNAPSHOT, TerminalDeltaEnvelope, TerminalFrameDelta, TerminalPalette,
    TerminalSnapshotEnvelope, TerminalSnapshotParams, TerminalSnapshotResult,
};
use cob_term_core::{Frame, FrameDelta};
use tokio::sync::mpsc;

use crate::{Client, ClientError, EventView, decode_payload, decode_result, protocol_violation};

impl Client {
    /// The transport must be owned by this desktop. A remote peer cannot
    /// obtain the pane token by advertising local capabilities.
    pub async fn session_create_local(
        &self,
        launch: &cob_server_protocol::SessionLaunch,
    ) -> Result<SessionCreateResult, ClientError> {
        if !self.is_local() {
            return Err(protocol_violation("desktop IPC required for local session"));
        }
        self.request_typed(METHOD_SESSION_CREATE, launch).await
    }

    pub async fn terminal_view(
        &self,
        session_id: &str,
        action: cob_server_protocol::TerminalViewAction,
    ) -> Result<cob_server_protocol::TerminalViewResult, ClientError> {
        self.request_typed(
            cob_server_protocol::METHOD_TERMINAL_VIEW,
            &cob_server_protocol::TerminalViewParams {
                session_id: session_id.into(),
                action,
            },
        )
        .await
    }

    /// `session.create` RPC.
    pub async fn session_create(
        &self,
        params: &SessionCreateParams,
    ) -> Result<SessionCreateResult, ClientError> {
        self.request_typed(METHOD_SESSION_CREATE, params).await
    }

    /// `session.list` RPC.
    pub async fn session_list(&self) -> Result<SessionListResult, ClientError> {
        let value = self
            .request(METHOD_SESSION_LIST, serde_json::json!({}))
            .await?;
        decode_result(METHOD_SESSION_LIST, value)
    }

    /// `session.attach` RPC.
    pub async fn session_attach(
        &self,
        params: &SessionAttachParams,
    ) -> Result<SessionAttachResult, ClientError> {
        self.request_typed(METHOD_SESSION_ATTACH, params).await
    }

    /// `session.detach` RPC.
    pub async fn session_detach(&self, session_id: &str) -> Result<OperationResult, ClientError> {
        self.request_typed(
            METHOD_SESSION_DETACH,
            &SessionDetachParams {
                session_id: session_id.to_string(),
            },
        )
        .await
    }

    /// `session.close` RPC.
    pub async fn session_close(&self, session_id: &str) -> Result<OperationResult, ClientError> {
        self.request_typed(
            METHOD_SESSION_CLOSE,
            &SessionCloseParams {
                session_id: session_id.to_string(),
            },
        )
        .await
    }

    /// `session.input` RPC.
    pub async fn session_input(
        &self,
        session_id: &str,
        input: SessionInput,
    ) -> Result<OperationResult, ClientError> {
        self.request_typed(
            METHOD_SESSION_INPUT,
            &SessionInputParams {
                session_id: session_id.to_string(),
                input,
            },
        )
        .await
    }

    /// `session.resize` RPC: the only request that resizes the authoritative
    /// session.
    pub async fn session_resize(
        &self,
        session_id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<OperationResult, ClientError> {
        self.request_typed(
            METHOD_SESSION_RESIZE,
            &SessionResizeParams {
                session_id: session_id.to_string(),
                cols,
                rows,
            },
        )
        .await
    }

    /// `session.ack` RPC: acknowledge the highest applied delta or snapshot
    /// sequence.
    pub async fn session_ack(
        &self,
        session_id: &str,
        seq: u64,
    ) -> Result<OperationResult, ClientError> {
        self.request_typed(
            METHOD_SESSION_ACK,
            &SessionAckParams {
                session_id: session_id.to_string(),
                seq,
            },
        )
        .await
    }

    /// `session.set_palette` RPC.
    pub async fn session_set_palette(
        &self,
        session_id: &str,
        palette: TerminalPalette,
    ) -> Result<OperationResult, ClientError> {
        self.request_typed(
            METHOD_SESSION_SET_PALETTE,
            &SessionSetPaletteParams {
                session_id: session_id.to_string(),
                palette,
            },
        )
        .await
    }

    /// `terminal.snapshot` RPC.
    pub async fn terminal_snapshot(
        &self,
        session_id: &str,
    ) -> Result<TerminalSnapshotResult, ClientError> {
        self.request_typed(
            METHOD_TERMINAL_SNAPSHOT,
            &TerminalSnapshotParams {
                session_id: session_id.to_string(),
            },
        )
        .await
    }

    /// Attach to one session and return its typed push stream.
    ///
    /// The event receiver is registered before `session.attach` is sent so no
    /// push between the response and stream setup can be missed. Snapshot mode
    /// builds the mirror frame from the attach snapshot; resume mode replays
    /// the attach result's deltas onto `current`, which is required for resume.
    pub async fn attach_session(
        &self,
        params: &SessionAttachParams,
        current: Option<Frame>,
    ) -> Result<AttachedSession, ClientError> {
        let id = params.session_id.clone();
        let receiver = self
            .events_matching(move |e| {
                matches!(
                    e.topic.as_str(),
                    TOPIC_TERMINAL_SNAPSHOT | TOPIC_TERMINAL_DELTA | TOPIC_SESSION_EVENT
                ) && e
                    .payload
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .is_none_or(|s| s == id)
            })
            .await;
        let result = self.session_attach(params).await?;
        if result.session.session_id != params.session_id {
            return Err(protocol_violation(format!(
                "session.attach returned session {} for requested {}",
                result.session.session_id, params.session_id
            )));
        }
        match result.mode {
            SessionAttachMode::Snapshot => {
                if !result.deltas.is_empty() {
                    return Err(protocol_violation(format!(
                        "snapshot attach carried {} unexpected deltas",
                        result.deltas.len()
                    )));
                }
                let snapshot = result
                    .snapshot
                    .ok_or_else(|| protocol_violation("snapshot attach carried no snapshot"))?;
                Ok(AttachedSession {
                    receiver,
                    info: result.session,
                    generation: result.generation,
                    seq: result.seq,
                    frame: snapshot.into(),
                })
            }
            SessionAttachMode::Resume => {
                if result.snapshot.is_some() {
                    return Err(protocol_violation(
                        "resume attach carried an unexpected snapshot",
                    ));
                }
                let mut frame = current.ok_or_else(|| {
                    ClientError::Protocol(ProtocolError::new(
                        ErrorCode::InvalidParams,
                        "resume attach requires the current mirror frame",
                    ))
                })?;
                let last_acked = params.last_acked_seq.ok_or_else(|| {
                    protocol_violation("resume attach requires last_acked_seq in the request")
                })?;
                if result.seq < last_acked {
                    return Err(protocol_violation(format!(
                        "resume attach returned seq {} behind last acked seq {last_acked}",
                        result.seq
                    )));
                }
                let mut expected = last_acked
                    .checked_add(1)
                    .ok_or_else(|| protocol_violation("last acked sequence exhausted"))?;
                for envelope in &result.deltas {
                    if envelope.session_id != params.session_id {
                        return Err(protocol_violation(format!(
                            "resume delta belongs to session {}",
                            envelope.session_id
                        )));
                    }
                    if envelope.generation != result.generation {
                        return Err(protocol_violation(format!(
                            "resume delta generation {} does not match attach generation {}",
                            envelope.generation, result.generation
                        )));
                    }
                    if envelope.seq != expected {
                        return Err(protocol_violation(format!(
                            "resume delta seq {} breaks the expected sequence {expected}",
                            envelope.seq
                        )));
                    }
                    apply_delta(&mut frame, &envelope.delta)?;
                    expected = expected
                        .checked_add(1)
                        .ok_or_else(|| protocol_violation("resume delta sequence exhausted"))?;
                }
                let last_replayed = result
                    .deltas
                    .last()
                    .map(|envelope| envelope.seq)
                    .unwrap_or(last_acked);
                if last_replayed != result.seq {
                    return Err(protocol_violation(format!(
                        "resume attach replayed through seq {last_replayed} but reported seq {}",
                        result.seq
                    )));
                }
                Ok(AttachedSession {
                    receiver,
                    info: result.session,
                    generation: result.generation,
                    seq: result.seq,
                    frame,
                })
            }
        }
    }
}

/// One accepted push from an attached session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionUpdate {
    /// A terminal delta was applied to the mirror frame. `seq` is its delta
    /// sequence number and the value to acknowledge.
    Delta { seq: u64 },
    /// An authoritative snapshot replaced the mirror frame, for example after
    /// a dimension change (new generation) or a push-queue drop resync.
    /// `generation` and `seq` are the snapshot's coordinates: the mirror frame
    /// is now the complete state at `seq`, subsequent deltas continue from
    /// `seq + 1`, and the caller should publish the new frame and acknowledge
    /// this `seq`.
    Snapshot { generation: u64, seq: u64 },
    /// A session lifecycle or side-channel event.
    Event(SessionEventDto),
}

/// Typed consumer of authoritative pushes for one attached session.
///
/// Pushes for other sessions, other topics, older generations, stale
/// snapshots and duplicate sequences are ignored. A pushed snapshot from a
/// newer generation, or from the same generation at a higher sequence,
/// replaces the mirror frame atomically. Untrustworthy state is still a
/// protocol error: a delta for a newer generation without a snapshot, a
/// sequence gap, or a malformed payload cannot be applied, so the caller
/// should re-attach to obtain a fresh snapshot.
#[derive(Debug)]
pub struct AttachedSession {
    receiver: mpsc::UnboundedReceiver<EventView>,
    info: cob_server_protocol::SessionInfo,
    generation: u64,
    seq: u64,
    frame: Frame,
}

impl AttachedSession {
    pub fn session_id(&self) -> &str {
        &self.info.session_id
    }

    /// Initial metadata may predate this connection's event subscription.
    pub fn initial_info(&self) -> &cob_server_protocol::SessionInfo {
        &self.info
    }

    /// Session generation the mirror frame and deltas belong to.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Last delta sequence applied to the mirror frame.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Mirror frame rebuilt from the attach snapshot and applied deltas.
    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    pub fn into_frame(self) -> Frame {
        self.frame
    }

    /// Wait for the next accepted push addressed to this session.
    ///
    /// Returns [`ClientError::Closed`] when the connection closes.
    pub async fn recv(&mut self) -> Result<SessionUpdate, ClientError> {
        loop {
            let Some(event) = self.receiver.recv().await else {
                return Err(ClientError::Closed);
            };
            match event.topic.as_str() {
                TOPIC_TERMINAL_SNAPSHOT => {
                    let envelope: TerminalSnapshotEnvelope =
                        decode_payload(TOPIC_TERMINAL_SNAPSHOT, &event.payload)?;
                    if envelope.session_id != self.info.session_id {
                        continue;
                    }
                    if envelope.generation < self.generation {
                        continue;
                    }
                    if envelope.generation == self.generation && envelope.seq <= self.seq {
                        continue;
                    }
                    self.frame = envelope.snapshot.into();
                    self.generation = envelope.generation;
                    self.seq = envelope.seq;
                    return Ok(SessionUpdate::Snapshot {
                        generation: envelope.generation,
                        seq: envelope.seq,
                    });
                }
                TOPIC_TERMINAL_DELTA => {
                    let envelope: TerminalDeltaEnvelope =
                        decode_payload(TOPIC_TERMINAL_DELTA, &event.payload)?;
                    if envelope.session_id != self.info.session_id {
                        continue;
                    }
                    if envelope.generation < self.generation {
                        continue;
                    }
                    if envelope.generation > self.generation {
                        return Err(protocol_violation(format!(
                            "terminal delta generation {} is newer than attached generation {}",
                            envelope.generation, self.generation
                        )));
                    }
                    if envelope.seq <= self.seq {
                        continue;
                    }
                    let expected = self
                        .seq
                        .checked_add(1)
                        .ok_or_else(|| protocol_violation("terminal delta sequence exhausted"))?;
                    if envelope.seq != expected {
                        return Err(protocol_violation(format!(
                            "terminal delta seq {} skips expected seq {expected}",
                            envelope.seq
                        )));
                    }
                    apply_delta(&mut self.frame, &envelope.delta)?;
                    self.seq = envelope.seq;
                    return Ok(SessionUpdate::Delta { seq: envelope.seq });
                }
                TOPIC_SESSION_EVENT => {
                    let envelope: SessionEventEnvelope =
                        decode_payload(TOPIC_SESSION_EVENT, &event.payload)?;
                    if envelope.session_id != self.info.session_id {
                        continue;
                    }
                    return Ok(SessionUpdate::Event(envelope.event));
                }
                _ => continue,
            }
        }
    }
}

fn apply_delta(frame: &mut Frame, delta: &TerminalFrameDelta) -> Result<(), ClientError> {
    FrameDelta::from(delta.clone())
        .apply(frame)
        .map_err(|error| protocol_violation(format!("terminal delta rejected: {error}")))
}
