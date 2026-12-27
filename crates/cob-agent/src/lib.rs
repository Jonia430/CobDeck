//! Agent definitions, discovery and terminal status tracking.
//!
//! This crate is UI-free: the desktop app and the session actor share it.

pub mod chat;
mod definition;
mod detect;
mod discover;
mod process;
pub mod program_status;
mod recognition;
mod status;

pub use definition::{
    AGENT_LIMITS, AgentDefinition, AgentField, AgentLimits, AgentRef, AgentSource,
    DEFAULT_AGENT_COLOR, RegistryAgent, ShellKind, build_launch_command, builtin_catalog,
    normalize_list, quote_shell_token, resolve_argv, resolve_registry, tokenize_args,
    validate_definition,
};
pub use detect::{
    ManifestInfo, ManifestIssue, ManifestMatchKind, ManifestResolution, ManifestSource, Screen,
    ScreenDetection, ScreenState, configure_manifest_dir, detect, detect_for_version, has_profile,
    has_profile_for_version, manifest_info, resolve_manifest,
};
pub use discover::{
    AgentHealth, AgentView, DiscoveryOptions, PROBE_LIMIT, PROBE_TIMEOUT,
    apply_cached_agent_version, discover_local, extract_agent_version, find_executable,
    probe_local_agent_version, registry_from_definitions, searchable_bins, source_label,
};
pub use process::{
    PS_COMMAND, ProcessEntry, ProcessMatch, ProcessMatchKind, ProcessObservation, ProcessProbe,
    ProcessTerminal, ShellObservation, descendant_pids, discover_new_shell_from_ps, identify_agent,
    identify_agent_for_anchor_from_ps, identify_agent_from_ps,
    interactive_shell_for_anchor_from_ps, interactive_shell_pid_for_anchor_from_ps,
    interactive_shell_pid_from_ps, needs_command_line, observe_processes_for_anchor_from_ps,
    observe_processes_for_single_shell_from_ps, observe_processes_from_ps,
};
pub use program_status::{
    Kind, PendingInteraction, ProgramRecord, ProgramState, Progress, RECORDS, REPLY, Record,
    Records, Status as ProgramStatus, read as read_program_status,
};
pub use recognition::recognize_command;
pub use status::{
    ACTIVITY_BUCKETS, AgentDiagnostics, BLOCKED_AFTER_MS, MetaChange, OSC_STATE_TTL_MS,
    SessionMeta, SessionStatus, StatusReason, StatusTracker, WAIT_WINDOW_MS, strip_ansi,
};
