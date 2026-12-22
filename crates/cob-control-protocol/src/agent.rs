//! Agent state and identity metadata exposed by the control plane.
//!
//! The control protocol defines its own normalized state enum instead of
//! depending on `cob-session` or `cob-agent`. The names mirror the desktop
//! session status so the endpoint can project `SessionHandle::meta()` directly.

use serde::{Deserialize, Serialize};

/// Normalized agent status for one pane, serialized in `snake_case`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    /// The session is starting and its status has not been observed yet.
    #[default]
    Starting,
    /// An agent is detected, but its status cannot be determined.
    Unknown,
    /// The agent is actively producing output for a turn.
    Working,
    /// The agent is reasoning or waiting on a model response.
    Thinking,
    /// The agent is waiting for input from the user or a tool.
    Waiting,
    /// The agent is blocked on a permission prompt or confirmation.
    Blocked,
    /// The agent is idle and ready for input.
    Idle,
    /// The session process has exited.
    Exited,
    /// The session or agent failed.
    Error,
}

impl AgentStatus {
    /// Stable `snake_case` identifier used on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Unknown => "unknown",
            Self::Working => "working",
            Self::Thinking => "thinking",
            Self::Waiting => "waiting",
            Self::Blocked => "blocked",
            Self::Idle => "idle",
            Self::Exited => "exited",
            Self::Error => "error",
        }
    }

    /// Whether no further status transitions are expected.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Exited | Self::Error)
    }
}

/// Identity of the agent detected in a pane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    /// Stable agent definition id.
    pub id: String,
    /// Display name of the agent.
    pub name: String,
    /// Best-effort version of the running client, when established.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Normalized agent state snapshot returned by `whoami` and `list`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentState {
    /// Normalized status from session metadata.
    pub status: AgentStatus,
    /// Detected agent identity; `None` for a plain shell. `wait --agent-idle`
    /// requires this to be present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentInfo>,
    /// Current task summary reported by the agent, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Process exit code once the session has exited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
}
