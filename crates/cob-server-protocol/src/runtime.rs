//! Split deployment. The SSH channel for the session host stays connected while
//! the workspace service is replaced. Session ABI changes require negotiation.
use serde::{Deserialize, Serialize};

/// Advertised only by a child launched on a private, desktop-owned endpoint.
pub const CAPABILITY_LOCAL: &str = "runtime.local.v1";

/// One line on the launch pipe. Protocol traffic uses a separate IPC stream
/// per window so subscriptions, attachments and disconnects stay independent.
#[derive(Serialize, Deserialize)]
pub struct LocalEndpoint {
    pub endpoint: String,
    pub pid: u32,
}

pub const CAPABILITY_SPLIT_RUNTIME: &str = "runtime.split.v1";
pub const CAPABILITY_SESSION_HOST: &str = "runtime.sessionHost.v1";
pub const CAPABILITY_SERVICE: &str = "runtime.service.v1";
pub const METHOD_HOST_STATUS: &str = "sessionHost.status";
pub const METHOD_HOST_STOP: &str = "sessionHost.stop";
pub const METHOD_SERVICE_STOP: &str = "service.stop";
pub const METHOD_SERVICE_BIND: &str = "service.bindWorkspace";

/// A stop confirmation is valid only for this process and this exact task set.
/// Include disconnected sessions. Only this host owns the handles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostStatus {
    pub pid: u32,
    pub clients: usize,
    pub terminals: Vec<u64>,
    pub chats: Vec<(String, String, u64)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RuntimeRole {
    #[default]
    Combined,
    SessionHost,
    Service,
}

impl RuntimeRole {
    pub fn attach_flag(self) -> &'static str {
        match self {
            Self::Combined => "--attach",
            Self::SessionHost => "--attach-session-host",
            Self::Service => "--attach-service",
        }
    }

    pub fn daemon_flag(self) -> &'static str {
        match self {
            Self::Combined => "--daemon",
            Self::SessionHost => "--session-host",
            Self::Service => "--service",
        }
    }
}

/// Only the session host owns the workspace tree and live processes.
pub fn session_method(method: &str) -> bool {
    method.starts_with("session.")
        || method.starts_with("terminal.")
        || method.starts_with("tree.")
        || method.starts_with("sessionHost.")
        || (method.starts_with("agent.") && method != crate::METHOD_AGENT_DISCOVER)
        || method.starts_with("workspace.")
}
