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
//!   the `finished_unread` latch, the pending interaction queue and the
//!   canonical program status records reported through OSC 7501 (empty when no
//!   record has been reported), so a reconnecting client can restore its view
//!   without replaying intermediate changes.
//! - Every change of the snapshot (status, task, title, agent, exit code,
//!   working directory, finished-unread latch, pending queue or program status
//!   records) is pushed on topic [`TOPIC_AGENT_CHANGED`] with a
//!   [`AgentChangedEnvelope`] payload carrying the new sequence number.
//! - `agent.respond` resolves one pending interaction by id, writes the reply
//!   through the session's ordered input queue and returns the resulting
//!   snapshot. A repeated or unknown interaction id is `not_found` and writes
//!   nothing.
//! - `agent.seen` acknowledges the session's `finished_unread` latch: the
//!   server clears the latch in the session tracker and the resulting
//!   [`AgentSnapshot`] change is pushed on [`TOPIC_AGENT_CHANGED`]. An unknown
//!   session is `not_found`.
//! - `agent.discover` takes optional [`AgentDiscoveryParams`] and returns [`AgentDiscoveryResult`]:
//!   the server host's local agent discovery in registry order, with one
//!   [`AgentDiscoveryEntry`] per registry agent. `installed` is true when the
//!   agent executable was found, `path` is that executable, `version` is the
//!   bounded version probe result when available (omitted otherwise) and
//!   `health` mirrors `cob_agent::AgentHealth` (`ok`, `missing`,
//!   `probe_failed`). It requires [`CAPABILITY_AGENT`].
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
/// `agent.seen` takes [`AgentSnapshotParams`] and returns [`crate::OperationResult`]:
/// it acknowledges the session's `finished_unread` latch, clears it and
/// publishes the resulting snapshot change on [`TOPIC_AGENT_CHANGED`]. An
/// unknown session is `not_found`; malformed parameters map to
/// `invalid_params`.
pub const METHOD_AGENT_SEEN: &str = "agent.seen";
/// `agent.discover` takes optional [`AgentDiscoveryParams`] and returns [`AgentDiscoveryResult`],
/// local agent discovery on the server host in registry order.
pub const METHOD_AGENT_DISCOVER: &str = "agent.discover";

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

/// What a program reports it is doing through OSC 7501, matching
/// `cob_agent::ProgramState::label()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgramStateDto {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

/// One canonical program status record (OSC 7501) keyed by its identifier.
/// The root record keeps its empty identifier `""`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatusRecord {
    pub id: String,
    pub state: ProgramStateDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg: Option<String>,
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
    /// Latched after an agent turn finished with output the user has not
    /// acknowledged yet; cleared through `agent.seen`.
    #[serde(default)]
    pub finished_unread: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<PendingInteraction>,
    /// Canonical program status records in first-reported order; empty when
    /// no record has been reported.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub program_status: Vec<ProgramStatusRecord>,
}

/// Result of `agent.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentListResult {
    pub agents: Vec<AgentSnapshot>,
}

/// Health of one discovered agent, matching `cob_agent::AgentHealth`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentHealthDto {
    Ok,
    Missing,
    ProbeFailed,
}

/// An empty request still probes versions for the settings page. The
/// picker needs only the executable that the chat launcher would use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDiscoveryParams {
    #[serde(default)]
    pub for_chat: bool,
}

/// One agent discovered on the server host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDiscoveryEntry {
    /// Registry agent id, e.g. `claude`.
    pub id: String,
    /// Whether the agent executable was found on the server host.
    pub installed: bool,
    /// Resolved executable path; omitted when the agent is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Version reported by the bounded probe; omitted when unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Discovery health of the agent.
    pub health: AgentHealthDto,
}

/// Result of `agent.discover`: one entry per registry agent in registry order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDiscoveryResult {
    pub agents: Vec<AgentDiscoveryEntry>,
}

/// Parameters of `agent.snapshot` and `agent.seen`.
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
            finished_unread: true,
            pending: vec![PendingInteraction {
                id: "p-1".into(),
                kind: "permission".into(),
                prompt: "Allow edit?".into(),
                created_seq: 4,
            }],
            program_status: vec![
                ProgramStatusRecord {
                    id: String::new(),
                    state: ProgramStateDto::Blocked,
                    kind: Some("permission".into()),
                    progress: None,
                    app: Some("claude".into()),
                    title: None,
                    msg: Some("Allow edit?".into()),
                },
                ProgramStatusRecord {
                    id: "task/child".into(),
                    state: ProgramStateDto::Working,
                    kind: None,
                    progress: Some(40),
                    app: None,
                    title: Some("Nested".into()),
                    msg: None,
                },
            ],
        }
    }

    #[test]
    fn agent_constants_match_the_wire_names() {
        assert_eq!(CAPABILITY_AGENT, "agent");
        assert_eq!(METHOD_AGENT_LIST, "agent.list");
        assert_eq!(METHOD_AGENT_SNAPSHOT, "agent.snapshot");
        assert_eq!(METHOD_AGENT_RESPOND, "agent.respond");
        assert_eq!(METHOD_AGENT_SEEN, "agent.seen");
        assert_eq!(METHOD_AGENT_DISCOVER, "agent.discover");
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
        assert_eq!(value["finished_unread"], true);
        assert_eq!(value["agent"]["id"], "claude");
        assert_eq!(value["pending"][0]["created_seq"], 4);
        assert_eq!(value["program_status"][0]["id"], "");
        assert_eq!(value["program_status"][0]["state"], "blocked");
        assert_eq!(value["program_status"][1]["progress"], 40);
        assert!(value["program_status"][1].get("kind").is_none());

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
        assert!(!minimal.finished_unread);
        assert!(minimal.pending.is_empty());
        assert!(minimal.program_status.is_empty());
        let minimal_wire = serde_json::to_value(&minimal).unwrap();
        assert_eq!(minimal_wire["finished_unread"], false);
        let object = minimal_wire.as_object().unwrap();
        for key in [
            "agent",
            "title",
            "task",
            "cwd",
            "exit_code",
            "pending",
            "program_status",
        ] {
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
    fn program_state_variants_serialize_as_snake_case_labels() {
        let cases = [
            (ProgramStateDto::Idle, "idle"),
            (ProgramStateDto::Working, "working"),
            (ProgramStateDto::Done, "done"),
            (ProgramStateDto::Blocked, "blocked"),
            (ProgramStateDto::Error, "error"),
        ];
        for (state, label) in cases {
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                serde_json::json!(label)
            );
            let decoded: ProgramStateDto =
                serde_json::from_value(serde_json::json!(label)).unwrap();
            assert_eq!(decoded, state);
        }
    }

    #[test]
    fn program_status_records_round_trip_and_omit_absent_optionals() {
        let full = ProgramStatusRecord {
            id: "us-east/push".into(),
            state: ProgramStateDto::Working,
            kind: None,
            progress: Some(40),
            app: Some("deploy".into()),
            title: Some("US East".into()),
            msg: Some("Pushing image".into()),
        };
        let value = json_round_trip(&full);
        assert_eq!(value["id"], "us-east/push");
        assert_eq!(value["state"], "working");
        assert_eq!(value["progress"], 40);
        assert!(value.get("kind").is_none(), "None kind is omitted");

        let root = ProgramStatusRecord {
            id: String::new(),
            state: ProgramStateDto::Blocked,
            kind: Some("permission".into()),
            progress: None,
            app: None,
            title: None,
            msg: None,
        };
        let wire = json_round_trip(&root);
        assert_eq!(wire["id"], "");
        assert_eq!(wire["kind"], "permission");
        let object = wire.as_object().unwrap();
        for key in ["progress", "app", "title", "msg"] {
            assert!(!object.contains_key(key), "{key} should be omitted");
        }

        let minimal: ProgramStatusRecord =
            serde_json::from_value(serde_json::json!({"id": "", "state": "done"})).unwrap();
        assert_eq!(minimal.id, "");
        assert_eq!(minimal.state, ProgramStateDto::Done);
        assert_eq!(
            (minimal.kind.clone(), minimal.progress, minimal.app.clone()),
            (None, None, None)
        );
        assert_eq!((minimal.title.clone(), minimal.msg.clone()), (None, None));
    }

    #[test]
    fn agent_snapshot_without_program_status_stays_compatible_and_with_records_round_trips() {
        // Legacy payloads predating `program_status` still decode with an empty
        // list and keep omitting the field on re-serialization.
        let legacy: AgentSnapshot = serde_json::from_value(serde_json::json!({
            "session_id": "8",
            "seq": 2,
            "status": "idle",
            "running": true
        }))
        .unwrap();
        assert!(legacy.program_status.is_empty());
        let rewired = serde_json::to_value(&legacy).unwrap();
        assert!(!rewired.as_object().unwrap().contains_key("program_status"));

        let snapshot = sample_snapshot();
        let wire = json_round_trip(&snapshot);
        assert_eq!(wire["program_status"].as_array().unwrap().len(), 2);
        assert_eq!(wire["program_status"][0]["id"], "");
        assert_eq!(wire["program_status"][1]["id"], "task/child");
    }

    #[test]
    fn finished_unread_round_trips_and_defaults_false_for_legacy_payloads() {
        let mut snapshot = sample_snapshot();
        snapshot.finished_unread = true;
        let wire = json_round_trip(&snapshot);
        assert_eq!(wire["finished_unread"], true);

        // Legacy payloads predating `finished_unread` decode as false and
        // re-serialize the field explicitly.
        let legacy: AgentSnapshot = serde_json::from_value(serde_json::json!({
            "session_id": "8",
            "seq": 2,
            "status": "idle",
            "running": true
        }))
        .unwrap();
        assert!(!legacy.finished_unread);
        let rewired = serde_json::to_value(&legacy).unwrap();
        assert_eq!(rewired["finished_unread"], false);

        snapshot.finished_unread = false;
        let wire = json_round_trip(&snapshot);
        assert_eq!(wire["finished_unread"], false);
    }

    #[test]
    fn agent_discovery_dtos_round_trip_and_health_is_snake_case() {
        let cases = [
            (AgentHealthDto::Ok, "ok"),
            (AgentHealthDto::Missing, "missing"),
            (AgentHealthDto::ProbeFailed, "probe_failed"),
        ];
        for (health, label) in cases {
            assert_eq!(
                serde_json::to_value(health).unwrap(),
                serde_json::json!(label)
            );
            let decoded: AgentHealthDto = serde_json::from_value(serde_json::json!(label)).unwrap();
            assert_eq!(decoded, health);
        }

        let result = AgentDiscoveryResult {
            agents: vec![
                AgentDiscoveryEntry {
                    id: "claude".into(),
                    installed: true,
                    path: Some("/usr/local/bin/claude".into()),
                    version: Some("2.1.0".into()),
                    health: AgentHealthDto::Ok,
                },
                AgentDiscoveryEntry {
                    id: "codex".into(),
                    installed: false,
                    path: None,
                    version: None,
                    health: AgentHealthDto::Missing,
                },
            ],
        };
        let value = json_round_trip(&result);
        assert_eq!(value["agents"][0]["id"], "claude");
        assert_eq!(value["agents"][0]["health"], "ok");
        assert_eq!(value["agents"][0]["version"], "2.1.0");
        assert_eq!(value["agents"][1]["installed"], false);
        let absent = value["agents"][1].as_object().unwrap();
        assert!(!absent.contains_key("path"));
        assert!(!absent.contains_key("version"));

        let minimal: AgentDiscoveryEntry = serde_json::from_value(serde_json::json!({
            "id": "opencode",
            "installed": true,
            "health": "probe_failed"
        }))
        .unwrap();
        assert_eq!(minimal.path, None);
        assert_eq!(minimal.version, None);
        assert_eq!(minimal.health, AgentHealthDto::ProbeFailed);
        let minimal_wire = serde_json::to_value(&minimal).unwrap();
        assert!(!minimal_wire.as_object().unwrap().contains_key("path"));
        assert!(!minimal_wire.as_object().unwrap().contains_key("version"));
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
        let wire = json_round_trip(&error);
        assert!(wire.get("file_revision").is_none());
        assert_eq!(wire["code"], "not_found");
        assert!(!wire.as_object().unwrap().contains_key("retryable"));
        assert_eq!(ErrorCode::InvalidParams.as_str(), "invalid_params");
    }
}
