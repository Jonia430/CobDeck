//! Typed client API for authoritative server-hosted agent state.
//!
//! Thin wrappers over the `agent.*` RPCs plus [`AgentWatch`], a typed consumer
//! of the `agent.changed` pushes addressed to one session. The watched
//! snapshot is always the complete state, including the pending interaction
//! queue, so it can replace the previous snapshot atomically.

use cob_server_protocol::{
    AgentChangedEnvelope, AgentDiscoveryResult, AgentListResult, AgentRespondParams,
    AgentRespondResult, AgentSnapshot, AgentSnapshotParams, METHOD_AGENT_DISCOVER,
    METHOD_AGENT_LIST, METHOD_AGENT_RESPOND, METHOD_AGENT_SEEN, METHOD_AGENT_SNAPSHOT,
    OperationResult, SessionInput, TOPIC_AGENT_CHANGED,
};
use tokio::sync::mpsc;

use crate::{Client, ClientError, EventView, decode_payload, decode_result, protocol_violation};

impl Client {
    /// `agent.list` RPC: one complete snapshot per hosted session.
    pub async fn agent_list(&self) -> Result<AgentListResult, ClientError> {
        let value = self
            .request(METHOD_AGENT_LIST, serde_json::json!({}))
            .await?;
        decode_result(METHOD_AGENT_LIST, value)
    }

    /// `agent.snapshot` RPC: the current complete snapshot of one session,
    /// including its pending interaction queue.
    pub async fn agent_snapshot(&self, session_id: &str) -> Result<AgentSnapshot, ClientError> {
        self.request_typed(
            METHOD_AGENT_SNAPSHOT,
            &AgentSnapshotParams {
                session_id: session_id.to_string(),
            },
        )
        .await
    }

    /// `agent.respond` RPC: resolve one pending interaction by id and return
    /// the resulting snapshot.
    pub async fn agent_respond(
        &self,
        session_id: &str,
        interaction_id: &str,
        input: SessionInput,
    ) -> Result<AgentRespondResult, ClientError> {
        self.request_typed(
            METHOD_AGENT_RESPOND,
            &AgentRespondParams {
                session_id: session_id.to_string(),
                interaction_id: interaction_id.to_string(),
                input,
            },
        )
        .await
    }

    /// `agent.discover` RPC: local agent discovery on the server host in
    /// registry order.
    pub async fn agent_discover(&self) -> Result<AgentDiscoveryResult, ClientError> {
        let value = self
            .request(METHOD_AGENT_DISCOVER, serde_json::json!({}))
            .await?;
        decode_result(METHOD_AGENT_DISCOVER, value)
    }

    /// Ask for launchers without version probes. Older servers ignore
    /// the extra field and return their normal discovery result.
    pub async fn agent_discover_for_chat(&self) -> Result<AgentDiscoveryResult, ClientError> {
        self.request_typed(
            METHOD_AGENT_DISCOVER,
            &cob_server_protocol::AgentDiscoveryParams { for_chat: true },
        )
        .await
    }

    /// `agent.seen` RPC: acknowledge the session's `finished_unread` latch.
    ///
    /// The server clears the latch and pushes the resulting snapshot change on
    /// `agent.changed`. Protocol errors such as `not_found` pass through.
    pub async fn agent_seen(&self, session_id: &str) -> Result<(), ClientError> {
        let _: OperationResult = self
            .request_typed(
                METHOD_AGENT_SEEN,
                &AgentSnapshotParams {
                    session_id: session_id.to_string(),
                },
            )
            .await?;
        Ok(())
    }

    /// Watch one session's authoritative agent state and return a typed push
    /// stream.
    ///
    /// The event receiver is registered before `agent.snapshot` is sent so no
    /// `agent.changed` push between the response and stream setup can be
    /// missed. The initial snapshot is the complete `agent.snapshot` result,
    /// including its pending interaction queue.
    ///
    /// After a reconnect, call `watch_agent` again on the new client: the
    /// fresh baseline `agent.snapshot` restores the complete state (including
    /// pending interactions) without replaying intermediate changes.
    pub async fn watch_agent(&self, session_id: &str) -> Result<AgentWatch, ClientError> {
        let id = session_id.to_owned();
        let receiver = self
            .events_matching(move |e| {
                e.topic == TOPIC_AGENT_CHANGED
                    && e.payload
                        .get("session_id")
                        .and_then(|v| v.as_str())
                        .is_none_or(|s| s == id)
            })
            .await;
        let snapshot = self.agent_snapshot(session_id).await?;
        if snapshot.session_id != session_id {
            return Err(protocol_violation(format!(
                "agent.snapshot returned session {} for requested {session_id}",
                snapshot.session_id
            )));
        }
        Ok(AgentWatch {
            receiver,
            session_id: session_id.to_string(),
            snapshot,
        })
    }
}

/// Typed consumer of authoritative agent pushes for one session.
///
/// Pushes for other topics, other sessions and stale or duplicate sequences
/// are ignored. A push with a higher sequence number replaces the complete
/// watched snapshot; a sequence gap is accepted because a server that dropped
/// intermediate pushes resends the full current snapshot. An inconsistent
/// envelope or malformed payload is an error.
#[derive(Debug)]
pub struct AgentWatch {
    receiver: mpsc::UnboundedReceiver<EventView>,
    session_id: String,
    snapshot: AgentSnapshot,
}

impl AgentWatch {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Current complete snapshot, including the pending interaction queue.
    pub fn snapshot(&self) -> &AgentSnapshot {
        &self.snapshot
    }

    /// Wait for the next accepted `agent.changed` push for this session.
    ///
    /// Returns [`ClientError::Closed`] when the connection closes.
    pub async fn recv(&mut self) -> Result<AgentSnapshot, ClientError> {
        loop {
            let Some(event) = self.receiver.recv().await else {
                return Err(ClientError::Closed);
            };
            if event.topic != TOPIC_AGENT_CHANGED {
                continue;
            }
            let envelope: AgentChangedEnvelope =
                decode_payload(TOPIC_AGENT_CHANGED, &event.payload)?;
            if envelope.session_id != self.session_id {
                continue;
            }
            if envelope.snapshot.session_id != envelope.session_id {
                return Err(protocol_violation(format!(
                    "agent.changed snapshot belongs to session {} but envelope is for {}",
                    envelope.snapshot.session_id, envelope.session_id
                )));
            }
            if envelope.snapshot.seq != envelope.seq {
                return Err(protocol_violation(format!(
                    "agent.changed snapshot seq {} does not match envelope seq {}",
                    envelope.snapshot.seq, envelope.seq
                )));
            }
            if envelope.seq <= self.snapshot.seq {
                continue;
            }
            self.snapshot = envelope.snapshot;
            return Ok(self.snapshot.clone());
        }
    }
}
