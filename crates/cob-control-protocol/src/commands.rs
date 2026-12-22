//! Control command DTOs: requests, parameters, results, and pane metadata.
//!
//! Commands are tagged by a `command` field using `kebab-case` names. Fields
//! named `pane_id` or `tab_id` are optional targets that default to the
//! caller's own pane or current tab; the endpoint resolves and authorizes them
//! against the live layout for every request.

use serde::{Deserialize, Serialize};

use crate::agent::{AgentState, AgentStatus};

/// Default timeout for `wait` when `timeout_ms` is omitted.
pub const DEFAULT_WAIT_TIMEOUT_MS: u64 = 30_000;

fn default_enter() -> bool {
    true
}

fn default_wait_timeout_ms() -> u64 {
    DEFAULT_WAIT_TIMEOUT_MS
}

fn is_true(value: &bool) -> bool {
    *value
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One control command sent by a client.
///
/// The variant tag is the `command` field; parameter fields are inlined next
/// to it. Commands without parameters serialize as `{"command":"whoami"}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
pub enum ControlCommand {
    /// Describe the authenticated caller.
    Whoami,
    /// List tabs and panes in the caller's workspace.
    List,
    /// Split the target pane (default caller) with a new pane.
    Split(SplitParams),
    /// Create a new tab in the caller's workspace.
    NewTab(NewTabParams),
    /// Set the custom title of the target pane (default caller).
    RenamePane(RenamePaneParams),
    /// Set the title of the target tab (default caller's current tab).
    RenameTab(RenameTabParams),
    /// Write input to the target pane's ordered session queue.
    Send(SendParams),
    /// Capture the latest visible text of the target pane (default caller).
    Capture(CaptureParams),
    /// Wait for an agent, process exit, or pattern condition.
    Wait(WaitParams),
    /// End the session of the target pane (default caller).
    Kill(KillParams),
    /// Move in-app focus to the target pane (default caller) without stealing
    /// OS window focus.
    Focus(FocusParams),
}

/// Split axis for [`SplitParams`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitDirection {
    /// Stack the new pane below the target.
    Row,
    /// Place the new pane beside the target.
    Column,
}

/// Parameters of `split`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SplitParams {
    /// Split axis.
    pub direction: SplitDirection,
    /// Target pane; `None` splits the caller's own pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    /// Working directory for the new pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Command to run in the new pane instead of the default shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<String>,
    /// Title for the new pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Split ratio in `0.0..=1.0`; defaults to the layout's even split.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f32>,
    /// Do not move in-app focus to the new pane.
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_focus: bool,
}

/// Result of `split`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SplitResult {
    /// Id of the newly created pane.
    pub pane_id: String,
    /// Tab that owns the new pane.
    pub tab_id: String,
}

/// Parameters of `new-tab`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTabParams {
    /// Tab title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Working directory for the tab's first pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Command to run instead of the default shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<String>,
    /// Do not move in-app focus to the new tab.
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_focus: bool,
}

/// Result of `new-tab`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTabResult {
    /// Id of the new tab.
    pub tab_id: String,
    /// Id of the tab's first pane.
    pub pane_id: String,
}

/// Parameters of `rename-pane`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenamePaneParams {
    /// Target pane; `None` renames the caller's own pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    /// New custom title.
    pub title: String,
}

/// Result of `rename-pane`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenamePaneResult {
    /// Pane whose title changed.
    pub pane_id: String,
    /// Applied title.
    pub title: String,
}

/// Parameters of `rename-tab`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameTabParams {
    /// Target tab; `None` targets the caller's current tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    /// New tab title.
    pub title: String,
}

/// Result of `rename-tab`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameTabResult {
    /// Tab whose title changed.
    pub tab_id: String,
    /// Applied title.
    pub title: String,
}

/// Parameters of `send`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendParams {
    /// Target pane; `None` sends to the caller's own pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    /// Text to write to the session input queue.
    pub text: String,
    /// Append a carriage return after `text`. Defaults to `true`; `--no-enter`
    /// sets this to `false`.
    #[serde(default = "default_enter", skip_serializing_if = "is_true")]
    pub enter: bool,
}

/// Result of `send`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendResult {
    /// Pane that accepted the input.
    pub pane_id: String,
    /// Number of bytes queued, including the appended carriage return.
    pub bytes: u64,
}

/// Parameters of `capture`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureParams {
    /// Target pane; `None` captures the caller's own pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
}

/// Result of `capture`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureResult {
    /// Pane whose visible screen was captured.
    pub pane_id: String,
    /// Latest `Frame::visible_text()` snapshot; read-only, no ANSI replay.
    pub text: String,
}

/// Condition waited on by [`WaitParams`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum WaitCondition {
    /// Wait until a detected agent returns to `Idle`.
    ///
    /// The endpoint requires `AgentState::agent` to be present and first
    /// observes the agent leave `Idle` before accepting the next `Idle`, so a
    /// `wait` issued right after `send` does not return immediately. Plain
    /// shells are rejected with an error directing the caller to `Exit` or
    /// `Pattern`.
    AgentIdle,
    /// Wait until the pane's session exits.
    Exit,
    /// Wait until the visible text contains `pattern`.
    Pattern {
        /// Literal or regex pattern as defined by the endpoint's matcher.
        pattern: String,
    },
}

/// Parameters of `wait`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitParams {
    /// Target pane; `None` waits on the caller's own pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    /// Condition that completes the wait.
    pub condition: WaitCondition,
    /// Timeout in milliseconds before the endpoint answers `timeout`.
    #[serde(
        default = "default_wait_timeout_ms",
        skip_serializing_if = "skip_default_timeout"
    )]
    pub timeout_ms: u64,
}

fn skip_default_timeout(value: &u64) -> bool {
    *value == DEFAULT_WAIT_TIMEOUT_MS
}

/// Result of `wait`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitResult {
    /// Pane that satisfied the condition.
    pub pane_id: String,
    /// Condition that was satisfied.
    pub condition: WaitCondition,
    /// Process exit code when the session has exited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Agent status observed at completion, for agent-aware waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_status: Option<AgentStatus>,
    /// Captured visible text at completion, when relevant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured: Option<String>,
}

/// Parameters of `kill`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KillParams {
    /// Target pane; `None` kills the caller's own session. Only the caller or
    /// a pane/tab it created may be killed; sessions are never matched by
    /// process name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
}

/// Result of `kill`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KillResult {
    /// Pane whose session was ended.
    pub pane_id: String,
    /// Whether a live session was terminated.
    pub killed: bool,
}

/// Parameters of `focus`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FocusParams {
    /// Target pane; `None` focuses the caller's own pane. Focus changes the
    /// in-app active tab, active pane, and keyboard focus only; it never grabs
    /// OS window focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
}

/// Result of `focus`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FocusResult {
    /// Pane that now has in-app focus.
    pub pane_id: String,
    /// Tab that now owns in-app focus.
    pub tab_id: String,
}

/// Kind of host that owns a pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostKind {
    /// A local pane on the desktop host.
    Local,
    /// A pane backed by an SSH transport.
    Ssh,
    /// A pane backed by a `cobdeck-server` session.
    Server,
}

/// Host identity returned by `whoami`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostInfo {
    /// Host transport kind.
    pub kind: HostKind,
    /// Local hostname, or the remote target label for remote panes.
    pub name: String,
}

/// Result of `whoami`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhoamiResult {
    /// Authenticated caller pane id.
    pub pane_id: String,
    /// Tab currently containing the caller pane.
    pub tab_id: String,
    /// Workspace currently containing the caller pane.
    pub workspace_id: String,
    /// Current working directory of the caller pane, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Current pane title, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Normalized agent state of the caller pane.
    pub agent: AgentState,
    /// Host of the caller pane.
    pub host: HostInfo,
}

/// Metadata of one pane in the caller's workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneInfo {
    /// Stable pane id.
    pub pane_id: String,
    /// Current display title, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Explicit custom title, when one was set by `rename-pane`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_title: Option<String>,
    /// Current working directory, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Normalized agent state of the pane.
    pub agent: AgentState,
    /// Whether this pane is the caller itself.
    pub is_self: bool,
    /// Whether the caller created this pane.
    pub created_by_caller: bool,
    /// Whether the caller may control this pane (self or self-created).
    pub controllable: bool,
}

/// Metadata of one tab in the caller's workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabInfo {
    /// Stable tab id.
    pub tab_id: String,
    /// Current tab title.
    pub title: String,
    /// Whether this is the workspace's active tab.
    pub active: bool,
    /// Whether the caller created this tab.
    pub created_by_caller: bool,
    /// Panes in layout order.
    pub panes: Vec<PaneInfo>,
}

/// Result of `list`.
///
/// The scope is read-only and limited to the caller's workspace: it never
/// crosses workspaces or hosts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListResult {
    /// Workspace whose tabs are listed.
    pub workspace_id: String,
    /// Tabs in display order.
    pub tabs: Vec<TabInfo>,
}

/// Result payload of a successful command, tagged by `command`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
pub enum ControlResult {
    /// Result of `whoami`.
    Whoami(WhoamiResult),
    /// Result of `list`.
    List(ListResult),
    /// Result of `split`.
    Split(SplitResult),
    /// Result of `new-tab`.
    NewTab(NewTabResult),
    /// Result of `rename-pane`.
    RenamePane(RenamePaneResult),
    /// Result of `rename-tab`.
    RenameTab(RenameTabResult),
    /// Result of `send`.
    Send(SendResult),
    /// Result of `capture`.
    Capture(CaptureResult),
    /// Result of `wait`.
    Wait(WaitResult),
    /// Result of `kill`.
    Kill(KillResult),
    /// Result of `focus`.
    Focus(FocusResult),
}

impl ControlResult {
    /// Command tag matching the result payload.
    pub const fn command_name(&self) -> &'static str {
        match self {
            Self::Whoami(_) => "whoami",
            Self::List(_) => "list",
            Self::Split(_) => "split",
            Self::NewTab(_) => "new-tab",
            Self::RenamePane(_) => "rename-pane",
            Self::RenameTab(_) => "rename-tab",
            Self::Send(_) => "send",
            Self::Capture(_) => "capture",
            Self::Wait(_) => "wait",
            Self::Kill(_) => "kill",
            Self::Focus(_) => "focus",
        }
    }
}
