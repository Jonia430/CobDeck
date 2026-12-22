//! Agent state wire contract for the M3 authoritative-agent model.
//!
//! The server is the single authority for each hosted session's normalized
//! agent state: the mapped status, the identified agent (absent for an unknown
//! or non-agent session, which keeps the plain terminal projection), the
//! pending interactive prompts and a per-session monotonic sequence number.
//!
//! # Semantics
//!
//! - `agent.list` returns one [`AgentSnapshot`] per hosted session.
//! - `agent.snapshot` always returns the current complete snapshot, including
//!   the pending interaction queue, so a reconnecting client can restore its
//!   view without replaying intermediate changes.
//! - Every change of the snapshot (status, task, title, agent, exit code,
//!   working directory or pending queue) is pushed on topic
//!   [`TOPIC_AGENT_CHANGED`] with a [`AgentChangedEnvelope`] payload carrying
//!   the new sequence number.
//! - `agent.respond` resolves one pending interaction by id, writes the reply
//!   through the session's ordered input queue and returns the resulting
//!   snapshot. A repeated or unknown interaction id is `not_found` and writes
//!   nothing.
//! - Malformed parameters map to `invalid_params`; an unknown session or
//!   interaction maps to `not_found`.
//!
//! These DTOs are plain transport payloads: this module does not depend on
//! `cob-agent` and never holds status-tracking state.

use serde::{Deserialize, Serialize};

use crate::SessionInput;

/// Capability advertised by servers that host agent state RPCs and pushes.
pub const CAPABILITY_AGENT: &str = "agent";

pub const METHOD_AGENT_LIST: &str = "agent.list";
pub const METHOD_AGENT_SNAPSHOT: &str = "agent.snapshot";
pub const METHOD_AGENT_RESPOND: &str = "agent.respond";

/// Topic of snapshots pushed when a session's agent state changes.
pub const TOPIC_AGENT_CHANGED: &str = "agent.changed";

/// Normalized agent status, matching `cob_agent::SessionStatus::label()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatusDto {
    Starting,
    Unknown,
    Working,
    Thinking,
    Waiting,
    Blocked,
    Idle,
    Exited,
    Error,
}

/// Identity of the running agent. A snapshot with no `agent` keeps the plain
/// terminal projection (unknown or non-agent session).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentIdentity {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// One interactive prompt awaiting a reply, in creation order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingInteraction {
    pub id: String,
    /// Prompt kind such as `permission`, `question` or `auth`; extensible.
    pub kind: String,
    pub prompt: String,
    /// Snapshot sequence at which this entry was created.
    pub created_seq: u64,
}

/// Complete authoritative agent state of one session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSnapshot {
    pub session_id: String,
    pub seq: u64,
    pub status: AgentStatusDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<PendingInteraction>,
}

/// Result of `agent.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentListResult {
    pub agents: Vec<AgentSnapshot>,
}

/// Parameters of `agent.snapshot`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSnapshotParams {
    pub session_id: String,
}

/// Parameters of `agent.respond`. The reply reuses [`SessionInput`] so it takes
/// the same ordered input path as `session.input`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRespondParams {
    pub session_id: String,
    pub interaction_id: String,
    pub input: SessionInput,
}

/// Result of `agent.respond`: the snapshot after the interaction was resolved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRespondResult {
    pub snapshot: AgentSnapshot,
}

/// Payload of an `agent.changed` push.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentChangedEnvelope {
    pub session_id: String,
    pub seq: u64,
    pub snapshot: AgentSnapshot,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ErrorCode, ProtocolError};
    use serde::de::DeserializeOwned;
    use std::fmt::Debug;

    fn json_round_trip<T>(value: &T) -> serde_json::Value
    where
        T: Serialize + DeserializeOwned + PartialEq + Debug,
    {
        let encoded = serde_json::to_value(value).expect("serialize");
        let decoded: T = serde_json::from_value(encoded.clone()).expect("deserialize");
        assert_eq!(&decoded, value);
        encoded
    }

    fn sample_snapshot() -> AgentSnapshot {
        AgentSnapshot {
            session_id: "7".into(),
            seq: 4,
            status: AgentStatusDto::Blocked,
            agent: Some(AgentIdentity {
                id: "claude".into(),
                name: Some("Claude Code".into()),
                version: Some("2.1.0".into()),
            }),
            title: Some("fix tests".into()),
            task: Some("run cargo test".into()),
            cwd: Some("/srv/app".into()),
            exit_code: None,
            running: true,
            pending: vec![PendingInteraction {
                id: "p-1".into(),
                kind: "permission".into(),
                prompt: "Allow edit?".into(),
                created_seq: 4,
            }],
        }
    }

    #[test]
    fn agent_constants_match_the_wire_names() {
        assert_eq!(CAPABILITY_AGENT, "agent");
        assert_eq!(METHOD_AGENT_LIST, "agent.list");
        assert_eq!(METHOD_AGENT_SNAPSHOT, "agent.snapshot");
        assert_eq!(METHOD_AGENT_RESPOND, "agent.respond");
        assert_eq!(TOPIC_AGENT_CHANGED, "agent.changed");
    }

    #[test]
    fn status_variants_serialize_as_snake_case_labels() {
        let cases = [
            (AgentStatusDto::Starting, "starting"),
            (AgentStatusDto::Unknown, "unknown"),
            (AgentStatusDto::Working, "working"),
            (AgentStatusDto::Thinking, "thinking"),
            (AgentStatusDto::Waiting, "waiting"),
            (AgentStatusDto::Blocked, "blocked"),
            (AgentStatusDto::Idle, "idle"),
            (AgentStatusDto::Exited, "exited"),
            (AgentStatusDto::Error, "error"),
        ];
        for (status, label) in cases {
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                serde_json::json!(label)
            );
            let decoded: AgentStatusDto = serde_json::from_value(serde_json::json!(label)).unwrap();
            assert_eq!(decoded, status);
        }
    }

    #[test]
    fn agent_dtos_round_trip_and_omit_absent_optionals() {
        let snapshot = sample_snapshot();
        let value = json_round_trip(&snapshot);
        assert!(value.get("exit_code").is_none());
        assert_eq!(value["agent"]["id"], "claude");
        assert_eq!(value["pending"][0]["created_seq"], 4);

        // Minimal snapshot: optional fields default to absent/empty and are
        // omitted on the wire, preserving the terminal projection.
        let minimal: AgentSnapshot = serde_json::from_value(serde_json::json!({
            "session_id": "3",
            "seq": 1,
            "status": "idle",
            "running": true
        }))
        .unwrap();
        assert_eq!(minimal.agent, None);
        assert_eq!(minimal.title, None);
        assert_eq!(minimal.task, None);
        assert_eq!(minimal.cwd, None);
        assert_eq!(minimal.exit_code, None);
        assert!(minimal.pending.is_empty());
        let minimal_wire = serde_json::to_value(&minimal).unwrap();
        let object = minimal_wire.as_object().unwrap();
        for key in ["agent", "title", "task", "cwd", "exit_code", "pending"] {
            assert!(!object.contains_key(key), "{key} should be omitted");
        }

        let identity = AgentIdentity {
            id: "codex".into(),
            name: None,
            version: None,
        };
        let wire = json_round_trip(&identity);
        assert!(!wire.as_object().unwrap().contains_key("name"));
        assert!(!wire.as_object().unwrap().contains_key("version"));

        json_round_trip(&AgentListResult {
            agents: vec![snapshot.clone()],
        });
        json_round_trip(&AgentSnapshotParams {
            session_id: "7".into(),
        });
        json_round_trip(&AgentRespondParams {
            session_id: "7".into(),
            interaction_id: "p-1".into(),
            input: SessionInput::text("always"),
        });
        json_round_trip(&AgentRespondResult {
            snapshot: snapshot.clone(),
        });
        let envelope = AgentChangedEnvelope {
            session_id: "7".into(),
            seq: 4,
            snapshot,
        };
        let wire = json_round_trip(&envelope);
        assert_eq!(wire["session_id"], "7");
        assert_eq!(wire["seq"], 4);
        assert_eq!(wire["snapshot"]["seq"], 4);
    }

    #[test]
    fn malformed_params_and_not_found_error_shapes() {
        // Missing required fields fail deserialization; the server maps the
        // failure to `invalid_params`.
        assert!(serde_json::from_value::<AgentSnapshotParams>(serde_json::json!({})).is_err());
        assert!(
            serde_json::from_value::<AgentRespondParams>(serde_json::json!({
                "session_id": "7",
                "interaction_id": "p-1"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<AgentRespondParams>(serde_json::json!({
                "session_id": "7",
                "interaction_id": "p-1",
                "input": { "kind": "unknown" }
            }))
            .is_err()
        );

        let error = ProtocolError::new(ErrorCode::NotFound, "interaction not found: p-1");
        let wire = json_round_trip(&ProtocolError {
            code: ErrorCode::NotFound,
            message: error.message.clone(),
            retryable: None,
        });
        assert_eq!(wire["code"], "not_found");
        assert!(!wire.as_object().unwrap().contains_key("retryable"));
        assert_eq!(ErrorCode::InvalidParams.as_str(), "invalid_params");
    }
}
