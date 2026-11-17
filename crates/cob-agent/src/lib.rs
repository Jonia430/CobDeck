//! Agent definitions, discovery and terminal status tracking.
//!
//! This crate is UI-free: the desktop app and the session actor share it.

mod definition;
mod detect;
mod discover;
mod process;
mod recognition;
mod status;

pub use definition::{
    AGENT_LIMITS, AgentDefinition, AgentField, AgentLimits, AgentRef, AgentSource,
    DEFAULT_AGENT_COLOR, RegistryAgent, ShellKind, build_launch_command, builtin_catalog,
    normalize_list, quote_shell_token, resolve_argv, resolve_registry, tokenize_args,
    validate_definition,
};
pub use detect::{Screen, ScreenDetection, ScreenState, detect, has_profile};
pub use discover::{
    AgentHealth, AgentView, DiscoveryOptions, PROBE_LIMIT, PROBE_TIMEOUT, discover_local,
    find_executable, registry_from_definitions, searchable_bins, source_label,
};
pub use process::{
    PS_COMMAND, ProcessEntry, ProcessMatch, ProcessMatchKind, ProcessObservation, ProcessProbe,
    descendant_pids, identify_agent, identify_agent_from_ps, interactive_shell_pid_from_ps,
    needs_command_line, observe_processes_from_ps,
};
pub use recognition::recognize_command;
pub use status::{
    ACTIVITY_BUCKETS, AgentDiagnostics, BLOCKED_AFTER_MS, MetaChange, OSC_STATE_TTL_MS,
    SessionMeta, SessionStatus, StatusReason, StatusTracker, WAIT_WINDOW_MS, strip_ansi,
};
