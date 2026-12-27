//! Transport-independent workspace runtime for `cobdeck-server`.
//!
//! `cob-server-core` owns the authoritative server-side state: opened
//! workspaces, the shared file watcher and event log, workspace-scoped file
//! operations and Git queries. It has no GPUI or transport dependency; the
//! `cobdeck-server` binary only moves protocol frames and pushes events.
//!
//! The crate is intentionally synchronous. Transports may call [`Core`] from a
//! worker thread or wrap calls in their own async runtime; the watcher runs on
//! its own thread and publishes batches into the per-workspace event log.

mod agents;
pub mod chat;
mod error;
mod files;
pub mod git;
mod host;
mod manager;
mod search;
mod sessions;
mod transfer;
pub use workspace::SessionManager;
mod push;
mod workspace;

pub use agents::{AGENT_PUSH_QUEUE_LIMIT, AgentHost, AgentHostError, AgentPushDrain, AgentStream};
pub use error::CoreError;
pub use sessions::{
    DELTA_RETENTION_LIMIT, SESSION_PUSH_QUEUE_LIMIT, SessionHost, SessionHostError, SessionPush,
    SessionPushDrain, SessionPushKind, SessionStream,
};
pub use workspace::{
    Core, CoreEvent, EVENT_LOG_LIMIT, EVENT_QUEUE_LIMIT, EventDrain, EventStream, LaggedEvents,
    NativeWorkspace, RecordPayload, WatchBatch, WorkspaceWatcher,
};
