//! Session status tracking: OSC 7501/133, activity, wait patterns and the
//! starting/working/thinking/waiting/blocked/idle heuristic.
//!
//! Time is passed in as milliseconds since session start so the state machine
//! is deterministic and testable without sleeping.

use std::sync::LazyLock;
use std::time::Instant;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::definition::{AgentRef, AgentSource};
use crate::detect::{self, Screen, ScreenDetection, ScreenState};
use crate::program_status;

pub const ACTIVITY_BUCKETS: usize = 48;
pub const WAIT_WINDOW_MS: u64 = 5 * 60 * 1000;
pub const BLOCKED_AFTER_MS: u64 = 45_000;
pub const OSC_STATE_TTL_MS: u64 = 8_000;
/// Consecutive screen observations required before Working -> plain idle.
const PENDING_IDLE_CONFIRMATIONS: u8 = 3;
/// Upper bound on the pending-idle hold, even if observations are slow.
const PENDING_IDLE_CAP_MS: u64 = 700;
/// Minimum time a trusted screen-manifest active state must last before its
/// end raises `finished_unread`. A single misread frame (the idle prompt
/// momentarily classified as working) lasts at most one screen poll, so
/// without this a hidden pane could sprout a false green "finished" dot.
const MIN_FINISHED_TURN_MS: u64 = 300;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    #[default]
    Starting,
    /// The agent is known, but no manifest applies to its client version.
    Unknown,
    Working,
    Thinking,
    Waiting,
    Blocked,
    Idle,
    Exited,
    Error,
}

impl SessionStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Exited | Self::Error)
    }

    pub fn label(self) -> &'static str {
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
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MetaChange {
    pub status: bool,
    pub title: bool,
    pub task: bool,
    pub agent: bool,
    pub exited: bool,
    /// An agent turn ended and the "finished, results ready" latch changed.
    pub finished: bool,
    /// The evidence behind the status changed even if the status did not. The
    /// UI needs this for the "Explain agent state" view.
    pub diagnostics: bool,
    /// Canonical OSC 7501 records or their derived pending interactions changed.
    pub program_status: bool,
}

impl MetaChange {
    pub fn changed(self) -> bool {
        self.status
            || self.title
            || self.task
            || self.agent
            || self.exited
            || self.finished
            || self.diagnostics
            || self.program_status
    }
}

#[derive(Clone, Debug)]
pub struct SessionMeta {
    pub name: String,
    pub title: Option<String>,
    pub task: Option<String>,
    pub status: SessionStatus,
    pub started_at: Instant,
    pub status_since_ms: u64,
    pub last_output_ms: Option<u64>,
    pub last_input_ms: Option<u64>,
    pub bytes_out: u64,
    pub activity: [u64; ACTIVITY_BUCKETS],
    pub exit_code: Option<i32>,
    pub ended_ms: Option<u64>,
    pub agent: Option<AgentRef>,
    pub agent_source: Option<AgentSource>,
    /// True from the moment an agent turn ends back at Idle until the UI
    /// acknowledges it (the pane is on screen or its workspace is visited).
    /// Only raised when the tracker saw that agent actively working, so an
    /// agent that merely sits at its prompt is never reported as finished.
    /// Never persisted.
    pub finished_unread: bool,
    /// Read-only evidence for the current status. Never persisted; surfaced by
    /// the "Explain agent state" command.
    pub diagnostics: AgentDiagnostics,
    /// Canonical OSC 7501 records for the attributed agent, in first-report
    /// order. A pure snapshot and never persisted. Empty while no agent is
    /// attributed or no canonical record is stored. Consumed by the future
    /// server AgentHost snapshot/state wiring (`agent.snapshot`/`agent.changed`).
    pub program_status: Vec<program_status::ProgramRecord>,
    /// Blocked canonical records as pending interactions, most recently
    /// updated first. A pure snapshot and never persisted. Empty without an
    /// attributed agent. Consumed by the future server AgentHost pending
    /// interaction queue.
    pub pending_interactions: Vec<program_status::PendingInteraction>,
}

/// Which layer produced the current status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusReason {
    #[default]
    Starting,
    /// A legacy JSON OSC 7501 integration report is within its TTL.
    Integration,
    /// A canonical OSC 7501 rev 0.4 record for the attributed agent.
    ProgramStatus,
    /// No manifest is applicable to the detected client version.
    NoApplicableManifest,
    /// A live approval UI overrode a non-blocked integration report.
    VisibleBlocker,
    /// A screen-manifest rule matched.
    ScreenManifest,
    /// The agent has a manifest but no rule matched; idle fallback.
    IdleFallback,
    /// Working is being held before a plain idle is published.
    PendingIdle,
    /// Output timing, wait patterns or activity (no manifest).
    Heuristic,
    Exited,
}

impl StatusReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Integration => "integration",
            Self::ProgramStatus => "program_status",
            Self::NoApplicableManifest => "no_applicable_manifest",
            Self::VisibleBlocker => "visible_blocker",
            Self::ScreenManifest => "screen_manifest",
            Self::IdleFallback => "idle_fallback",
            Self::PendingIdle => "pending_idle",
            Self::Heuristic => "heuristic",
            Self::Exited => "exited",
        }
    }
}

/// Evidence behind the current status, for support and for the "Explain agent
/// state" command. Mirrors Herdr's `agent explain` without exposing internal
/// rule tables.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentDiagnostics {
    /// The agent has a screen manifest, so manifest rules decide its state.
    pub has_manifest: bool,
    /// Active manifest source, version and any ignored-override warning.
    pub manifest: Option<crate::ManifestInfo>,
    /// Why no version-compatible manifest was selected.
    pub manifest_issue: Option<String>,
    /// Stable id of the rule that produced the latest screen detection.
    pub screen_rule: Option<String>,
    pub visible_idle: bool,
    pub visible_blocker: bool,
    pub visible_working: bool,
    /// Live legacy JSON OSC 7501 state (only while within [`OSC_STATE_TTL_MS`]).
    pub integration: Option<SessionStatus>,
    pub integration_age_ms: Option<u64>,
    /// Canonical OSC 7501 record currently driving the status, when an agent is
    /// attributed. Separate from `integration` so Explain can tell the
    /// rev 0.4 protocol apart from the legacy JSON dialect and screen rules.
    pub program_status: Option<program_status::ProgramRecord>,
    /// Age since `program_status` changed. Excluded from `same_evidence`.
    pub program_status_age_ms: Option<u64>,
    pub reason: StatusReason,
}

impl AgentDiagnostics {
    /// Compare everything except the ages, which advance on every evaluation
    /// and must not turn into a metadata event.
    fn same_evidence(&self, other: &Self) -> bool {
        self.has_manifest == other.has_manifest
            && self.manifest == other.manifest
            && self.manifest_issue == other.manifest_issue
            && self.screen_rule == other.screen_rule
            && self.visible_idle == other.visible_idle
            && self.visible_blocker == other.visible_blocker
            && self.visible_working == other.visible_working
            && self.integration == other.integration
            && self.program_status == other.program_status
            && self.reason == other.reason
    }
}

impl SessionMeta {
    pub fn elapsed_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }

    pub fn status_elapsed_ms(&self) -> u64 {
        self.elapsed_ms().saturating_sub(self.status_since_ms)
    }
}

pub struct StatusTracker {
    name: String,
    started_at: Instant,
    started_ms: u64,
    status: SessionStatus,
    status_since_ms: u64,
    last_output_ms: Option<u64>,
    last_input_ms: Option<u64>,
    bytes_out: u64,
    title: Option<String>,
    task: Option<String>,
    exit_code: Option<i32>,
    ended_ms: Option<u64>,
    agent: Option<AgentRef>,
    agent_source: Option<AgentSource>,
    /// See [`SessionMeta::finished_unread`].
    finished_unread: bool,
    /// The current active stretch is a real turn: the user typed into the
    /// agent, or a trusted report/manifest showed work. The startup output
    /// heuristic alone does not count, or every agent that prints its splash
    /// would mark itself finished before the first prompt.
    worked: bool,
    /// When `worked` was first raised in the current active stretch.
    worked_since_ms: Option<u64>,
    /// User input arrived since the current agent was attributed.
    user_input_since_agent: bool,
    activity: [u64; ACTIVITY_BUCKETS],
    activity_second: u64,
    waiting: bool,
    last_waiting_ms: Option<u64>,
    osc_state: Option<(SessionStatus, u64)>,
    /// Canonical OSC 7501 rev 0.4 records and the OSC 9;4 root fallback.
    records: program_status::Records,
    /// Unanswered OSC 7501 `?` queries seen since the last `reply`.
    pending_replies: usize,
    /// When the currently shown canonical record first appeared, for the
    /// diagnostic age. Canonical records have no TTL of their own.
    program_status_since_ms: Option<u64>,
    /// Last clock passed to `evaluate`, so `mark_seen` can re-evaluate.
    last_eval_ms: u64,
    scanner: OscScanner,
    /// The agent has a screen manifest, so manifest rules (not generic output
    /// timing) decide its state.
    screen_profile: bool,
    manifest_unavailable: bool,
    /// Last check for a hot-reloaded override being added or removed.
    last_profile_check_ms: u64,
    /// A manifest changed and the current screen must be evaluated again even
    /// when the terminal generation did not change.
    manifest_dirty: bool,
    /// Latest manifest result; `None` means no rule matched.
    screen_detection: Option<ScreenDetection>,
    /// Working -> plain idle is held briefly so a turn's last redraw does not
    /// flash "idle" before the final output settles.
    pending_idle_since: Option<u64>,
    pending_idle_confirmations: u8,
    diagnostics: AgentDiagnostics,
}

impl StatusTracker {
    pub fn new(name: impl Into<String>, now_ms: u64) -> Self {
        Self {
            name: name.into(),
            started_at: Instant::now(),
            started_ms: now_ms,
            status: SessionStatus::Starting,
            status_since_ms: now_ms,
            last_output_ms: None,
            last_input_ms: None,
            bytes_out: 0,
            title: None,
            task: None,
            exit_code: None,
            ended_ms: None,
            agent: None,
            agent_source: None,
            finished_unread: false,
            worked: false,
            worked_since_ms: None,
            user_input_since_agent: false,
            activity: [0; ACTIVITY_BUCKETS],
            activity_second: now_ms / 1000,
            waiting: false,
            last_waiting_ms: None,
            osc_state: None,
            records: program_status::Records::default(),
            pending_replies: 0,
            program_status_since_ms: None,
            last_eval_ms: now_ms,
            scanner: OscScanner::default(),
            screen_profile: false,
            manifest_unavailable: false,
            last_profile_check_ms: now_ms,
            manifest_dirty: false,
            screen_detection: None,
            pending_idle_since: None,
            pending_idle_confirmations: 0,
            diagnostics: AgentDiagnostics::default(),
        }
    }

    pub fn feed(&mut self, data: &[u8], now_ms: u64) -> MetaChange {
        let before = self.status;
        let before_finished = self.finished_unread;
        let before_title = self.title.clone();
        let before_task = self.task.clone();
        let before_program = self.authoritative_program_snapshot();
        if self.ended_ms.is_some() || data.is_empty() {
            return MetaChange::default();
        }

        self.shift_activity(now_ms);
        self.bytes_out = self.bytes_out.saturating_add(data.len() as u64);
        self.last_output_ms = Some(now_ms);
        self.activity[ACTIVITY_BUCKETS - 1] =
            self.activity[ACTIVITY_BUCKETS - 1].saturating_add(data.len() as u64);

        for event in self.scanner.feed(data) {
            match event {
                OscEvent::Title(title) => self.title = Some(title),
                OscEvent::State { state, task } => {
                    if let Some(state) = state {
                        self.osc_state = Some((state, now_ms));
                    }
                    if task.is_some() {
                        self.task = task;
                    }
                }
                OscEvent::ProgramStatus(status) => match status {
                    program_status::Status::Report(id, record) => {
                        self.records.report(id, record);
                    }
                    program_status::Status::Clear(id) => {
                        self.records.clear(id.as_deref());
                    }
                    program_status::Status::Query => {
                        self.pending_replies = self.pending_replies.saturating_add(1);
                    }
                },
                OscEvent::Progress(progress) => self.records.progress(progress),
                OscEvent::Reset => {
                    self.records.reset();
                    self.osc_state = None;
                    self.program_status_since_ms = None;
                }
                OscEvent::Shell(event) => match event {
                    ShellEvent::Prompt => {
                        self.waiting = false;
                        // A new shell prompt closes live reports but keeps a
                        // finished result until it is seen.
                        self.records.prompt();
                    }
                    ShellEvent::Start => {
                        self.set_status(SessionStatus::Working, now_ms);
                    }
                    ShellEvent::Done => {
                        self.set_status(SessionStatus::Idle, now_ms);
                    }
                },
            }
        }

        let clean = strip_ansi(&String::from_utf8_lossy(data));
        if !clean.trim().is_empty() && WAIT_PATTERNS.iter().any(|pattern| pattern.is_match(&clean))
        {
            // Only a matching question refreshes the latch. Unrelated output
            // must not clear it: the wait window is what keeps a prompt that
            // scrolled out of the feed visible, and `ShellEvent::Prompt`, an
            // exit or the window expiry clear it explicitly.
            self.waiting = true;
            self.last_waiting_ms = Some(now_ms);
        }

        let before_diagnostics = self.diagnostics.clone();
        self.evaluate(now_ms);
        MetaChange {
            status: before != self.status,
            title: before_title != self.title,
            task: before_task != self.task,
            agent: false,
            exited: false,
            finished: before_finished != self.finished_unread,
            diagnostics: !before_diagnostics.same_evidence(&self.diagnostics),
            program_status: before_program != self.authoritative_program_snapshot(),
        }
    }

    pub fn tick(&mut self, now_ms: u64) -> MetaChange {
        let before = self.status;
        let before_finished = self.finished_unread;
        if self.ended_ms.is_some() {
            return MetaChange::default();
        }
        self.shift_activity(now_ms);
        let before_diagnostics = self.diagnostics.clone();
        if now_ms.saturating_sub(self.last_profile_check_ms) >= 1_000 {
            self.last_profile_check_ms = now_ms;
            self.refresh_manifest_profile();
        }
        self.evaluate(now_ms);
        MetaChange {
            status: before != self.status,
            finished: before_finished != self.finished_unread,
            diagnostics: !before_diagnostics.same_evidence(&self.diagnostics),
            ..MetaChange::default()
        }
    }

    /// Evaluate the live screen against the agent's manifest.
    ///
    /// The actor calls this on a short cadence rather than per output chunk;
    /// integration reports (OSC 7501) still take precedence in `evaluate`.
    pub fn observe_screen(&mut self, screen: &Screen, now_ms: u64) -> MetaChange {
        let before = self.status;
        let before_finished = self.finished_unread;
        if self.ended_ms.is_some() {
            return MetaChange::default();
        }
        self.refresh_manifest_profile();
        let detection = self
            .agent
            .as_ref()
            .filter(|_| self.screen_profile)
            .and_then(|agent| {
                detect::detect_for_version(&agent.id, agent.version.as_deref(), screen)
            });
        if self.hold_plain_idle(&detection, now_ms) {
            return MetaChange::default();
        }
        let before_diagnostics = self.diagnostics.clone();
        self.record_detection(&detection);
        self.screen_detection = detection;
        self.evaluate(now_ms);
        self.manifest_dirty = false;
        MetaChange {
            status: before != self.status,
            finished: before_finished != self.finished_unread,
            diagnostics: !before_diagnostics.same_evidence(&self.diagnostics),
            ..MetaChange::default()
        }
    }

    fn record_detection(&mut self, detection: &Option<ScreenDetection>) {
        self.diagnostics.has_manifest = self.screen_profile;
        match detection {
            Some(detection) => {
                self.diagnostics.screen_rule = Some(detection.rule.clone());
                self.diagnostics.visible_idle = detection.visible_idle;
                self.diagnostics.visible_blocker = detection.visible_blocker;
                self.diagnostics.visible_working = detection.visible_working;
            }
            None => {
                self.diagnostics.screen_rule = None;
                self.diagnostics.visible_idle = false;
                self.diagnostics.visible_blocker = false;
                self.diagnostics.visible_working = false;
            }
        }
    }

    fn refresh_manifest_profile(&mut self) {
        let resolution = self
            .agent
            .as_ref()
            .map(|agent| detect::resolve_manifest(&agent.id, agent.version.as_deref()));
        let (next_profile, next_unavailable, next_manifest, next_issue) = match resolution {
            Some(detect::ManifestResolution::Selected(info)) => (true, false, Some(info), None),
            Some(detect::ManifestResolution::Unavailable { issue, .. }) => {
                (false, true, None, Some(issue.to_string()))
            }
            Some(detect::ManifestResolution::NotConfigured) | None => (false, false, None, None),
        };
        if self.screen_profile != next_profile
            || self.manifest_unavailable != next_unavailable
            || self.diagnostics.manifest != next_manifest
            || self.diagnostics.manifest_issue != next_issue
        {
            self.manifest_dirty = true;
        }
        self.screen_profile = next_profile;
        self.manifest_unavailable = next_unavailable;
        self.diagnostics.has_manifest = self.screen_profile;
        self.diagnostics.manifest = next_manifest;
        self.diagnostics.manifest_issue = next_issue;
    }

    /// Herdr holds a Working -> plain-idle transition for a few observations:
    /// the screen can look idle for one frame while the final output lands.
    /// An explicit prompt or blocker publishes immediately.
    fn hold_plain_idle(&mut self, next: &Option<ScreenDetection>, now_ms: u64) -> bool {
        if !self.screen_profile {
            return false;
        }
        let plain_idle = match next {
            Some(detection) => {
                detection.state == ScreenState::Idle
                    && !detection.visible_idle
                    && !detection.visible_blocker
            }
            None => true,
        };
        if self.status != SessionStatus::Working || !plain_idle {
            self.pending_idle_since = None;
            self.pending_idle_confirmations = 0;
            return false;
        }
        let Some(since) = self.pending_idle_since else {
            self.pending_idle_since = Some(now_ms);
            self.pending_idle_confirmations = 1;
            return true;
        };
        if now_ms.saturating_sub(since) >= PENDING_IDLE_CAP_MS {
            self.pending_idle_since = None;
            self.pending_idle_confirmations = 0;
            return false;
        }
        self.pending_idle_confirmations = self.pending_idle_confirmations.saturating_add(1);
        if self.pending_idle_confirmations < PENDING_IDLE_CONFIRMATIONS {
            return true;
        }
        self.pending_idle_since = None;
        self.pending_idle_confirmations = 0;
        false
    }

    pub fn input(&mut self, now_ms: u64) -> MetaChange {
        let before = self.status;
        let before_finished = self.finished_unread;
        let before_program = self.authoritative_program_snapshot();
        let before_diagnostics = self.diagnostics.clone();
        if self.ended_ms.is_some() {
            return MetaChange::default();
        }
        self.last_input_ms = Some(now_ms);
        self.waiting = false;
        self.pending_idle_since = None;
        self.pending_idle_confirmations = 0;
        // Typing into the agent acknowledges a finished/error result; leaving
        // the record would make the next canonical evaluation latch it again.
        self.records.seen();
        if self.agent.is_some() {
            // A prompt typed into the agent starts a turn the user is owed a
            // result for; input into a bare shell does not.
            self.user_input_since_agent = true;
            if !self.worked {
                self.worked = true;
                self.worked_since_ms = Some(now_ms);
            }
        }
        self.set_status(SessionStatus::Working, now_ms);
        self.refresh_program_status(now_ms);
        MetaChange {
            status: before != self.status,
            finished: before_finished != self.finished_unread,
            diagnostics: !before_diagnostics.same_evidence(&self.diagnostics),
            program_status: before_program != self.authoritative_program_snapshot(),
            ..MetaChange::default()
        }
    }

    pub fn exit(&mut self, code: Option<i32>, now_ms: u64, killed: bool) {
        if self.ended_ms.is_some() {
            return;
        }
        self.exit_code = code;
        self.ended_ms = Some(now_ms);
        self.status = if killed || code == Some(0) {
            SessionStatus::Exited
        } else {
            SessionStatus::Error
        };
        self.status_since_ms = now_ms;
        self.waiting = false;
        // The pane is gone; there is no result to look at any more.
        self.finished_unread = false;
        self.worked = false;
        self.worked_since_ms = None;
        self.user_input_since_agent = false;
        // The process is gone: canonical records have no live owner any more.
        self.records.reset();
        self.pending_replies = 0;
        self.program_status_since_ms = None;
        // The screen evidence described a live process; keeping it would make
        // "explain state" show a working or blocked agent that is gone.
        self.diagnostics.reason = StatusReason::Exited;
        self.diagnostics.screen_rule = None;
        self.diagnostics.visible_idle = false;
        self.diagnostics.visible_blocker = false;
        self.diagnostics.visible_working = false;
        self.diagnostics.integration = None;
        self.diagnostics.integration_age_ms = None;
        self.diagnostics.program_status = None;
        self.diagnostics.program_status_age_ms = None;
    }

    pub fn rename(&mut self, name: impl Into<String>) -> MetaChange {
        let name = name.into();
        let changed = self.name != name;
        self.name = name;
        MetaChange {
            title: changed,
            ..MetaChange::default()
        }
    }

    pub fn set_agent(
        &mut self,
        agent: Option<AgentRef>,
        source: Option<AgentSource>,
    ) -> MetaChange {
        let changed = self.agent != agent;
        let before_finished = self.finished_unread;
        let before_status = self.status;
        let before_diagnostics = self.diagnostics.clone();
        if !changed {
            // The process watcher reports the same agent every poll; wiping
            // the screen evidence each time made a blocked prompt flicker
            // back to idle and re-fired metadata events for nothing.
            self.agent_source = source;
            return MetaChange::default();
        }
        let before_program = self.authoritative_program_snapshot();
        // A previously attributed agent's records belong to that process. Do
        // not drop records on `None -> Some`: an agent may report immediately
        // at startup, before the process probe attributes it.
        if self.agent.is_some() {
            self.records.reset();
            self.program_status_since_ms = None;
        }
        self.agent = agent;
        self.agent_source = source;
        self.last_profile_check_ms = self.started_ms;
        self.refresh_manifest_profile();
        self.record_detection(&None);
        self.screen_detection = None;
        self.pending_idle_since = None;
        self.pending_idle_confirmations = 0;
        // A different agent (or none) owns the pane now; a result from the
        // previous one must not survive, and a turn starts only from input or
        // trusted evidence after this point.
        self.finished_unread = false;
        self.worked = false;
        self.worked_since_ms = None;
        self.user_input_since_agent = false;
        // Attribute or drop canonical records immediately: a report that
        // arrived before the process probe was attributed starts driving the
        // status now, and the previous agent's records stopped existing.
        self.evaluate(self.last_eval_ms);
        MetaChange {
            agent: changed,
            status: before_status != self.status,
            finished: before_finished != self.finished_unread,
            diagnostics: !before_diagnostics.same_evidence(&self.diagnostics),
            program_status: before_program != self.authoritative_program_snapshot(),
            ..MetaChange::default()
        }
    }

    pub fn status(&self) -> SessionStatus {
        self.status
    }

    /// Take the pending OSC 7501 `?` query reply in order. The actor writes
    /// these bytes back to the PTY through its ordered write path. Not tied to
    /// agent attribution: a program may query before the process probe sees it.
    pub fn reply(&mut self) -> Option<Vec<u8>> {
        if self.pending_replies == 0 {
            return None;
        }
        let count = std::mem::take(&mut self.pending_replies);
        Some(program_status::REPLY.repeat(count).into_bytes())
    }

    /// All canonical OSC 7501 records currently stored, in first-report order.
    /// Only an attributed agent (`agent().is_some()`) makes them authoritative;
    /// unattributed records are kept for diagnostics and must not drive badges,
    /// notifications or `finished_unread`.
    pub fn program_status(&self) -> Vec<program_status::ProgramRecord> {
        self.records.snapshot()
    }

    /// Pending interactions derived from blocked canonical records, most
    /// recently updated first. Empty without an attributed agent so terminal
    /// output cannot forge an agent approval prompt.
    pub fn pending_interactions(&self) -> Vec<program_status::PendingInteraction> {
        if self.agent.is_none() {
            return Vec::new();
        }
        self.records.pending_interactions()
    }

    fn authoritative_program_snapshot(
        &self,
    ) -> (
        Vec<program_status::ProgramRecord>,
        Vec<program_status::PendingInteraction>,
    ) {
        if self.agent.is_some() {
            (self.program_status(), self.pending_interactions())
        } else {
            (Vec::new(), Vec::new())
        }
    }

    pub fn agent(&self) -> Option<&AgentRef> {
        self.agent.as_ref()
    }

    /// The live OSC 0/2 title. This tracker is the only authority for the
    /// session title: the terminal emulator deliberately does not keep a
    /// second copy, and the actor feeds it the same bytes.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn agent_source(&self) -> Option<AgentSource> {
        self.agent_source
    }

    /// True when this agent has a screen manifest, so the actor should keep
    /// sampling the live screen. Plain shells and agents without a profile
    /// never pay for viewport reads.
    pub fn tracks_screen(&self) -> bool {
        self.screen_profile
    }

    /// True while a Working -> plain-idle transition waits for another screen
    /// sample. The actor must keep sampling even when the terminal generation
    /// has not changed, otherwise the pending transition can never confirm.
    pub fn needs_idle_confirmation(&self) -> bool {
        self.pending_idle_since.is_some() && self.ended_ms.is_none()
    }

    /// True when a hot-reloaded manifest needs the live screen re-evaluated.
    pub fn needs_screen_refresh(&self) -> bool {
        self.screen_profile && self.manifest_dirty && self.ended_ms.is_none()
    }

    pub fn started_at(&self) -> Instant {
        self.started_at
    }

    pub fn snapshot(&self) -> SessionMeta {
        let (program_status, pending_interactions) = self.authoritative_program_snapshot();
        SessionMeta {
            name: self.name.clone(),
            title: self.title.clone(),
            task: self.task.clone(),
            status: self.status,
            started_at: self.started_at,
            status_since_ms: self.status_since_ms,
            last_output_ms: self.last_output_ms,
            last_input_ms: self.last_input_ms,
            bytes_out: self.bytes_out,
            activity: self.activity,
            exit_code: self.exit_code,
            ended_ms: self.ended_ms,
            agent: self.agent.clone(),
            agent_source: self.agent_source,
            finished_unread: self.finished_unread,
            diagnostics: self.diagnostics.clone(),
            program_status,
            pending_interactions,
        }
    }

    fn set_status(&mut self, status: SessionStatus, now_ms: u64) {
        if self.status == status {
            return;
        }
        let before = self.status;
        self.status = status;
        self.status_since_ms = now_ms;
        self.note_turn_end(before, now_ms);
        if matches!(
            status,
            SessionStatus::Working
                | SessionStatus::Thinking
                | SessionStatus::Waiting
                | SessionStatus::Blocked
        ) && self.turn_is_real()
            && !self.worked
        {
            self.worked = true;
            self.worked_since_ms = Some(now_ms);
        }
    }

    /// Whether the current active stretch came from the user or a trusted
    /// source, rather than the generic output heuristic's startup transient.
    fn turn_is_real(&self) -> bool {
        self.user_input_since_agent
            || matches!(
                self.diagnostics.reason,
                StatusReason::Integration
                    | StatusReason::ProgramStatus
                    | StatusReason::ScreenManifest
                    | StatusReason::VisibleBlocker
            )
    }

    /// Maintain the "finished, results ready" latch across a status change.
    ///
    /// Only a transition out of active work raises it: an agent that starts
    /// and sits Idle (`Starting -> Idle`) never marks itself finished. A new
    /// turn (working, thinking, waiting or blocked) supersedes an unread
    /// result, because the user is clearly interacting with that pane again.
    fn note_turn_end(&mut self, before: SessionStatus, now_ms: u64) {
        let before_active = matches!(
            before,
            SessionStatus::Working
                | SessionStatus::Thinking
                | SessionStatus::Waiting
                | SessionStatus::Blocked
        );
        let explicit_turn = self.user_input_since_agent
            || matches!(
                self.diagnostics.reason,
                StatusReason::Integration | StatusReason::ProgramStatus
            );
        let sustained_turn = self
            .worked_since_ms
            .is_some_and(|since| now_ms.saturating_sub(since) >= MIN_FINISHED_TURN_MS);
        match self.status {
            SessionStatus::Idle
                if self.agent.is_some()
                    && self.worked
                    && before_active
                    && (explicit_turn || sustained_turn) =>
            {
                self.finished_unread = true;
            }
            SessionStatus::Working
            | SessionStatus::Thinking
            | SessionStatus::Waiting
            | SessionStatus::Blocked => {
                self.finished_unread = false;
            }
            _ => {}
        }
        if !matches!(
            self.status,
            SessionStatus::Working
                | SessionStatus::Thinking
                | SessionStatus::Waiting
                | SessionStatus::Blocked
        ) {
            // The turn, if there was one, is over; the next one starts from
            // fresh input or trusted evidence.
            self.worked = false;
            self.worked_since_ms = None;
            self.user_input_since_agent = false;
        }
    }

    /// The UI has shown the pane (or visited its workspace): drop the
    /// "finished, results ready" latch for this session and mark canonical
    /// done/error records seen.
    pub fn mark_seen(&mut self) -> MetaChange {
        let before_status = self.status;
        let before_finished = self.finished_unread;
        let before_diagnostics = self.diagnostics.clone();
        let before_program = self.authoritative_program_snapshot();
        self.finished_unread = false;
        let saw_records = self.records.seen();
        if saw_records {
            let now = self.last_eval_ms;
            self.evaluate(now);
        }
        MetaChange {
            status: before_status != self.status,
            finished: before_finished != self.finished_unread,
            diagnostics: !before_diagnostics.same_evidence(&self.diagnostics),
            program_status: before_program != self.authoritative_program_snapshot(),
            ..MetaChange::default()
        }
    }

    fn live_integration(&self, now_ms: u64) -> Option<(SessionStatus, u64)> {
        self.osc_state
            .filter(|(_, at)| now_ms.saturating_sub(*at) < OSC_STATE_TTL_MS)
    }

    fn refresh_integration(&mut self, now_ms: u64) {
        match self.live_integration(now_ms) {
            Some((state, at)) => {
                self.diagnostics.integration = Some(state);
                self.diagnostics.integration_age_ms = Some(now_ms.saturating_sub(at));
            }
            None => {
                self.diagnostics.integration = None;
                self.diagnostics.integration_age_ms = None;
            }
        }
    }

    /// Publish the canonical record currently driving the status as evidence.
    /// Unattributed records are retained in `records` but never become
    /// authoritative here, so terminal output cannot forge an agent state.
    fn refresh_program_status(&mut self, now_ms: u64) {
        let current = if self.agent.is_some() {
            self.records
                .shown()
                .map(|(id, record)| program_status::ProgramRecord {
                    id: id.to_string(),
                    record: record.clone(),
                })
        } else {
            None
        };
        if current != self.diagnostics.program_status {
            self.program_status_since_ms = current.as_ref().map(|_| now_ms);
        }
        if current.is_none() {
            self.program_status_since_ms = None;
        }
        self.diagnostics.program_status_age_ms = self
            .program_status_since_ms
            .map(|since| now_ms.saturating_sub(since));
        self.diagnostics.program_status = current;
    }

    fn evaluate(&mut self, now_ms: u64) {
        self.last_eval_ms = now_ms;
        if self.ended_ms.is_some() {
            return;
        }
        self.refresh_program_status(now_ms);
        self.refresh_integration(now_ms);
        let since_start = now_ms.saturating_sub(self.started_ms);
        let visible_blocker = self
            .screen_detection
            .as_ref()
            .is_some_and(|detection| detection.visible_blocker);
        // 1. Live canonical OSC 7501 records for an attributed agent.
        if let Some(evidence) = self.diagnostics.program_status.clone() {
            if visible_blocker && evidence.record.state != program_status::ProgramState::Blocked {
                // A visible approval UI still overrides a non-blocked report.
                self.diagnostics.reason = StatusReason::VisibleBlocker;
                self.set_status(SessionStatus::Blocked, now_ms);
            } else {
                self.diagnostics.reason = StatusReason::ProgramStatus;
                let status = canonical_session_status(evidence.record.state);
                self.set_status(status, now_ms);
                if evidence.record.state == program_status::ProgramState::Done {
                    // `done` is a completed turn the user has not seen yet; it
                    // stays latched until `mark_seen` clears the record.
                    self.finished_unread = true;
                }
            }
            return;
        }
        // 2. Legacy JSON dialect (8s TTL) stays compatible and keeps its
        // existing precedence over the screen manifest.
        if let Some((state, _)) = self.live_integration(now_ms) {
            // Herdr lets a live approval UI override a non-blocked
            // integration report; an integration that already reports
            // blocked stays blocked.
            if visible_blocker && state != SessionStatus::Blocked {
                self.diagnostics.reason = StatusReason::VisibleBlocker;
                self.set_status(SessionStatus::Blocked, now_ms);
            } else {
                self.diagnostics.reason = StatusReason::Integration;
                self.set_status(state, now_ms);
            }
            return;
        }
        if self.manifest_unavailable {
            self.diagnostics.reason = StatusReason::NoApplicableManifest;
            self.set_status(SessionStatus::Unknown, now_ms);
            return;
        }
        if self.bytes_out == 0 && since_start < 2500 {
            self.diagnostics.reason = StatusReason::Starting;
            self.set_status(SessionStatus::Starting, now_ms);
            return;
        }
        let since_output = self
            .last_output_ms
            .map(|at| now_ms.saturating_sub(at))
            .unwrap_or(since_start);
        if self.screen_profile {
            // A pending Working -> plain-idle confirmation holds across the
            // actor's 8ms ticks; only `observe_screen` can release it.
            if self.pending_idle_since.is_some() {
                self.diagnostics.reason = StatusReason::PendingIdle;
                self.set_status(SessionStatus::Working, now_ms);
                return;
            }
            match &self.screen_detection {
                Some(detection) => {
                    let status = match detection.state {
                        ScreenState::Working => Some(SessionStatus::Working),
                        ScreenState::Blocked => Some(SessionStatus::Blocked),
                        ScreenState::Idle => Some(SessionStatus::Idle),
                        // A known overlay (transcript viewer/model picker):
                        // keep whatever state was already established.
                        ScreenState::Skip => None,
                    };
                    if let Some(status) = status {
                        self.diagnostics.reason = StatusReason::ScreenManifest;
                        self.set_status(status, now_ms);
                    }
                    return;
                }
                None => {
                    // Herdr's known-agent fallback is idle. The 3s guard
                    // covers the gap between launching an agent and its UI.
                    if self.status == SessionStatus::Starting && since_start < 3000 {
                        return;
                    }
                    self.diagnostics.reason = StatusReason::IdleFallback;
                    self.set_status(SessionStatus::Idle, now_ms);
                    return;
                }
            }
        }
        self.diagnostics.reason = StatusReason::Heuristic;
        if since_output < 2200 {
            self.set_status(SessionStatus::Working, now_ms);
            return;
        }
        if self.waiting
            && self
                .last_waiting_ms
                .is_some_and(|at| now_ms.saturating_sub(at) < WAIT_WINDOW_MS)
        {
            self.set_status(
                if since_output > BLOCKED_AFTER_MS {
                    SessionStatus::Blocked
                } else {
                    SessionStatus::Waiting
                },
                now_ms,
            );
            return;
        }
        if since_output < 45_000 {
            self.set_status(SessionStatus::Thinking, now_ms);
            return;
        }
        self.set_status(SessionStatus::Idle, now_ms);
    }

    fn shift_activity(&mut self, now_ms: u64) {
        let second = now_ms / 1000;
        if second <= self.activity_second {
            return;
        }
        let shift = (second - self.activity_second).min(ACTIVITY_BUCKETS as u64) as usize;
        if shift >= ACTIVITY_BUCKETS {
            self.activity = [0; ACTIVITY_BUCKETS];
        } else {
            self.activity.rotate_left(shift);
            for slot in self.activity.iter_mut().rev().take(shift) {
                *slot = 0;
            }
        }
        self.activity_second = second;
    }
}

static WAIT_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"\[[yY]/[nN]\]",
        r"\([yY]/[nN]\)",
        r"(?i)\[[yY]es/[nN]o\]",
        r"\[[aA]llow\]",
        r"\[[dD]eny\]",
        r"(?i)\b(allow|approve|permit|continue|proceed|overwrite|delete)\b[^\n]{0,80}\?",
        r"(?i)do you want to (allow|continue|proceed|run|overwrite|delete)",
        r"(?i)press (enter|any key) to continue",
        r"(?i)waiting for (your )?(input|approval|confirmation)",
        r"(?m)^\s*[❯›]\s*\d+[.)]",
        r"(?im)^\s*\d+[.)]\s*(yes|no|allow|deny)\b",
        r"(?i)are you sure\?",
        r"(?m)\[[a-zA-Z ]{2,20}\]\s*$",
    ]
    .iter()
    .map(|pattern| Regex::new(pattern).expect("valid wait pattern"))
    .collect()
});

/// A cheap ANSI stripper for status/wait matching; not used for rendering.
pub fn strip_ansi(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            if ch == '\n' || ch == '\r' || ch == '\t' || !ch.is_control() {
                output.push(ch);
            }
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                let mut escaped = false;
                for next in chars.by_ref() {
                    if next == '\u{7}' {
                        break;
                    }
                    if escaped && next == '\\' {
                        break;
                    }
                    escaped = next == '\u{1b}';
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    output
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ShellEvent {
    Prompt,
    Start,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OscEvent {
    Title(String),
    State {
        state: Option<SessionStatus>,
        task: Option<String>,
    },
    ProgramStatus(program_status::Status),
    Progress(program_status::Progress),
    Shell(ShellEvent),
    /// Full terminal reset (`ESC c` / RIS).
    Reset,
}

#[derive(Default, PartialEq, Eq)]
enum OscScanState {
    #[default]
    Ground,
    /// Saw `ESC` outside a sequence: `]` starts an OSC and `c` is RIS.
    Escape,
    /// Inside `ESC ] ...`.
    Osc,
    /// Saw `ESC` inside an OSC; `\\` terminates it.
    OscEscape,
}

/// Longest OSC payload buffered per sequence. The protocol limit is 4096
/// bytes from `ESC ]` through the terminator; the extra room keeps an
/// oversized legacy JSON report readable so the canonical parser can reject it
/// by its real length.
const MAX_OSC_PAYLOAD: usize = 8192;

/// Incremental OSC/RIS scanner. It handles an escape sequence split across any
/// number of PTY reads and reports events in stream order.
#[derive(Default)]
struct OscScanner {
    state: OscScanState,
    payload: Vec<u8>,
    /// Full payload length, even when only the prefix was buffered.
    payload_len: usize,
    overflowed: bool,
}

impl OscScanner {
    fn feed(&mut self, data: &[u8]) -> Vec<OscEvent> {
        let mut events = Vec::new();
        for &byte in data {
            match self.state {
                OscScanState::Ground => {
                    if byte == 0x1b {
                        self.state = OscScanState::Escape;
                    }
                }
                OscScanState::Escape => match byte {
                    b']' => {
                        self.begin_osc();
                        self.state = OscScanState::Osc;
                    }
                    b'c' => {
                        events.push(OscEvent::Reset);
                        self.state = OscScanState::Ground;
                    }
                    0x1b => {}
                    _ => self.state = OscScanState::Ground,
                },
                OscScanState::Osc => match byte {
                    0x07 => {
                        if let Some(event) = self.finish(1) {
                            events.push(event);
                        }
                        self.state = OscScanState::Ground;
                    }
                    0x1b => self.state = OscScanState::OscEscape,
                    _ => {
                        if self.payload.len() < MAX_OSC_PAYLOAD {
                            self.payload.push(byte);
                        } else {
                            self.overflowed = true;
                        }
                        self.payload_len = self.payload_len.saturating_add(1);
                    }
                },
                OscScanState::OscEscape => match byte {
                    // ST is `ESC \`; the payload was complete before the ESC.
                    b'\\' => {
                        if let Some(event) = self.finish(2) {
                            events.push(event);
                        }
                        self.state = OscScanState::Ground;
                    }
                    // Some programs start a new OSC without terminating the
                    // previous one; keep only the newer payload.
                    b']' => {
                        self.begin_osc();
                        self.state = OscScanState::Osc;
                    }
                    0x1b => {}
                    // Any other escape aborts this OSC.
                    _ => {
                        self.begin_osc();
                        self.state = OscScanState::Ground;
                    }
                },
            }
        }
        events
    }

    fn begin_osc(&mut self) {
        self.payload.clear();
        self.payload_len = 0;
        self.overflowed = false;
    }

    fn finish(&mut self, term_len: usize) -> Option<OscEvent> {
        let payload = std::mem::take(&mut self.payload);
        let payload_len = self.payload_len;
        let overflowed = std::mem::replace(&mut self.overflowed, false);
        self.payload_len = 0;
        let length = 2 + payload_len + term_len;
        if overflowed {
            // Still report the real size for a 7501 sequence so the canonical
            // parser logs the limit violation instead of silently ignoring it.
            if payload.starts_with(b"7501;") {
                let _ = program_status::read(&[], length);
            }
            return None;
        }
        parse_osc(&payload, length)
    }
}

/// Task text from an integration report. Control characters are stripped:
/// terminal output must not be able to inject newlines or escape sequences
/// into the sidebar or the status label.
fn clean_task(value: &str) -> Option<String> {
    let text: String = value
        .chars()
        .filter(|character| !character.is_control())
        .take(160)
        .collect();
    (!text.trim().is_empty()).then_some(text)
}

fn parse_osc(payload: &[u8], length: usize) -> Option<OscEvent> {
    let (code, rest) = match payload.iter().position(|&byte| byte == b';') {
        Some(at) => (&payload[..at], &payload[at + 1..]),
        None => (payload, &[][..]),
    };
    match code {
        b"0" | b"1" | b"2" => {
            let text = String::from_utf8_lossy(rest);
            let title: String = text
                .chars()
                .filter(|ch| !ch.is_control())
                .collect::<String>()
                .trim()
                .chars()
                .take(160)
                .collect();
            (!title.is_empty()).then_some(OscEvent::Title(title))
        }
        b"7501" => {
            // The legacy JSON dialect starts with `{`; route it directly so
            // valid JSON reports do not log a canonical validation warning.
            if rest.trim_ascii_start().starts_with(b"{") {
                return parse_legacy_7501(rest);
            }
            if let Some(status) = program_status::read(rest, length) {
                return Some(OscEvent::ProgramStatus(status));
            }
            parse_legacy_7501(rest)
        }
        b"133" => {
            let kind = *rest.first()?;
            match kind {
                b'A' => Some(OscEvent::Shell(ShellEvent::Prompt)),
                b'C' => Some(OscEvent::Shell(ShellEvent::Start)),
                b'D' => Some(OscEvent::Shell(ShellEvent::Done)),
                _ => None,
            }
        }
        b"9" => parse_progress(rest).map(OscEvent::Progress),
        _ => None,
    }
}

/// The legacy CobDeck JSON dialect (`{"state":"working","task":"..."}`) and
/// the older plain-task fallback (`OSC 7501; <text>`).
fn parse_legacy_7501(rest: &[u8]) -> Option<OscEvent> {
    let text = String::from_utf8_lossy(rest);
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
        let state = value
            .get("state")
            .or_else(|| value.get("status"))
            .and_then(|value| value.as_str())
            .and_then(map_state);
        let task = value
            .get("task")
            .or_else(|| value.get("label"))
            .and_then(|value| value.as_str())
            .and_then(clean_task);
        return Some(OscEvent::State { state, task });
    }
    // A body that looks like a canonical `key=value` report or a query was
    // rejected whole by the strict parser; do not turn it into task text.
    let trimmed = rest.trim_ascii();
    if trimmed.starts_with(b"{") || trimmed.starts_with(b"?") || trimmed.contains(&b'=') {
        return None;
    }
    clean_task(&text).map(|task| OscEvent::State {
        state: None,
        task: Some(task),
    })
}

/// Parse `OSC 9 ; 4 ; <state> [; <progress>]` into a progress report.
fn parse_progress(rest: &[u8]) -> Option<program_status::Progress> {
    let mut parts = rest.split(|&byte| byte == b';');
    if parts.next()? != b"4" {
        return None;
    }
    let state = std::str::from_utf8(parts.next()?).ok()?;
    let value = parts.next().and_then(parse_progress_value);
    match state {
        "0" => Some(program_status::Progress::Remove),
        "1" => Some(program_status::Progress::Set(value)),
        "2" => Some(program_status::Progress::Error(value)),
        "3" => Some(program_status::Progress::Indeterminate),
        "4" => Some(program_status::Progress::Pause(value)),
        _ => None,
    }
}

fn parse_progress_value(bytes: &[u8]) -> Option<u8> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let value: u32 = std::str::from_utf8(bytes).ok()?.parse().ok()?;
    (value <= 100).then_some(value as u8)
}

fn map_state(value: &str) -> Option<SessionStatus> {
    match value {
        "working" | "running" | "busy" => Some(SessionStatus::Working),
        "thinking" => Some(SessionStatus::Thinking),
        "waiting" => Some(SessionStatus::Waiting),
        "blocked" => Some(SessionStatus::Blocked),
        "idle" | "done" => Some(SessionStatus::Idle),
        "unknown" => Some(SessionStatus::Unknown),
        "error" => Some(SessionStatus::Error),
        _ => None,
    }
}

fn canonical_session_status(state: program_status::ProgramState) -> SessionStatus {
    match state {
        program_status::ProgramState::Idle => SessionStatus::Idle,
        program_status::ProgramState::Working => SessionStatus::Working,
        program_status::ProgramState::Done => SessionStatus::Idle,
        program_status::ProgramState::Blocked => SessionStatus::Blocked,
        program_status::ProgramState::Error => SessionStatus::Error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude_agent() -> AgentRef {
        AgentRef::new("claude", "Claude Code", "claude", "#d97757")
    }

    fn screen(lines: &[&str]) -> Screen {
        Screen {
            title: String::new(),
            lines: lines.iter().map(|line| line.to_string()).collect(),
        }
    }

    #[test]
    fn screen_manifest_drives_agent_status() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"booting", 1000);

        tracker.observe_screen(
            &screen(&[
                "Do you want to proceed?",
                "❯ 1. Yes",
                "  2. No",
                "esc to cancel · tab to amend",
            ]),
            1100,
        );
        assert_eq!(tracker.snapshot().status, SessionStatus::Blocked);

        tracker.observe_screen(&screen(&["──────────", "❯ ", "──────────"]), 1200);
        assert_eq!(tracker.snapshot().status, SessionStatus::Idle);
    }

    #[test]
    fn ask_question_dialog_blocks_and_does_not_finish_the_turn() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"booting", 1000);
        tracker.observe_screen(
            &screen(&["  \u{23f5}\u{23f5} accept edits on \u{b7} esc to interrupt"]),
            1100,
        );
        assert_eq!(tracker.snapshot().status, SessionStatus::Working);

        // Screen text from a real Claude Code 2.1.355 AskUserQuestion dialog.
        let change = tracker.observe_screen(
            &screen(&[
                "  Ask \u{b7} Fruit",
                "",
                "  Which fruit do you prefer?",
                "  \u{276f} 1. Apple",
                "       Crisp pome fruit, red or green.",
                "    2. Banana",
                "       Sweet tropical fruit in a peel.",
                "    3. Type something else",
                "",
                "  \u{2191}/\u{2193} to navigate \u{b7} enter to select \u{b7} esc to cancel",
            ]),
            1600,
        );
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Blocked);
        assert_eq!(
            meta.diagnostics.screen_rule.as_deref(),
            Some("blocked_form")
        );
        assert!(!meta.finished_unread);
        assert!(change.status);
    }

    #[test]
    fn only_a_finished_agent_turn_raises_the_finished_latch() {
        let mut tracker = StatusTracker::new("claude", 0);

        // Idle during startup is not a finished turn: the agent never worked.
        tracker.set_agent(Some(claude_agent()), None);
        tracker.set_status(SessionStatus::Idle, 100);
        assert!(!tracker.snapshot().finished_unread);

        // A turn the user starts ends in a result.
        tracker.input(150);
        tracker.set_status(SessionStatus::Idle, 300);
        assert!(tracker.snapshot().finished_unread);
        assert!(tracker.mark_seen().finished);
        assert!(!tracker.snapshot().finished_unread);
        assert!(
            !tracker.mark_seen().finished,
            "acknowledging twice is a no-op"
        );

        // A blocked turn the user resolves also ends in a readable result.
        tracker.input(350);
        tracker.set_status(SessionStatus::Blocked, 400);
        assert!(!tracker.snapshot().finished_unread);
        tracker.set_status(SessionStatus::Idle, 500);
        assert!(tracker.snapshot().finished_unread);

        // Starting a new turn supersedes the unread result.
        tracker.input(550);
        tracker.set_status(SessionStatus::Working, 600);
        assert!(!tracker.snapshot().finished_unread);
    }

    #[test]
    fn the_startup_output_heuristic_is_not_a_finished_turn() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);

        // Before the manifest's idle screen arrives, the splash output makes
        // the generic heuristic run for a moment. That is not a user turn.
        tracker.diagnostics.reason = StatusReason::Heuristic;
        tracker.set_status(SessionStatus::Working, 100);
        tracker.diagnostics.reason = StatusReason::ScreenManifest;
        tracker.set_status(SessionStatus::Idle, 200);

        assert!(
            !tracker.snapshot().finished_unread,
            "an agent's splash output must not mark it finished"
        );
    }

    #[test]
    fn a_manifest_working_screen_is_a_real_turn_without_input() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        // An agent started with an initial prompt works without a later input.
        tracker.diagnostics.reason = StatusReason::ScreenManifest;
        tracker.set_status(SessionStatus::Working, 100);
        tracker.set_status(SessionStatus::Idle, 500);
        assert!(tracker.snapshot().finished_unread);
    }

    #[test]
    fn a_transient_working_screen_flicker_does_not_raise_the_finished_latch() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.diagnostics.reason = StatusReason::ScreenManifest;
        tracker.set_status(SessionStatus::Working, 100);
        // Shorter than one settled turn: an idle screen misread for a single
        // poll must not turn a hidden pane green.
        tracker.set_status(SessionStatus::Idle, 300);
        assert!(
            !tracker.snapshot().finished_unread,
            "a one-poll working flicker must not count as a finished turn"
        );
    }

    #[test]
    fn replacing_or_exiting_the_agent_clears_the_finished_latch() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.diagnostics.reason = StatusReason::Heuristic;
        tracker.input(50);
        tracker.set_status(SessionStatus::Working, 100);
        tracker.set_status(SessionStatus::Idle, 200);
        assert!(tracker.snapshot().finished_unread);

        let change = tracker.set_agent(None, None);
        assert!(change.finished);
        assert!(!tracker.snapshot().finished_unread);

        tracker.set_agent(Some(claude_agent()), None);
        tracker.diagnostics.reason = StatusReason::Heuristic;
        tracker.input(250);
        tracker.set_status(SessionStatus::Working, 300);
        tracker.set_status(SessionStatus::Idle, 400);
        assert!(tracker.snapshot().finished_unread);
        tracker.exit(Some(0), 500, false);
        assert!(!tracker.snapshot().finished_unread);
    }

    #[test]
    fn diagnostics_explain_a_screen_rule() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"booting", 1000);
        tracker.observe_screen(
            &screen(&[
                "Do you want to proceed?",
                "❯ 1. Yes",
                "  2. No",
                "esc to cancel · tab to amend",
            ]),
            1100,
        );
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Blocked);
        assert!(meta.diagnostics.has_manifest);
        assert_eq!(meta.diagnostics.reason, StatusReason::ScreenManifest);
        assert_eq!(
            meta.diagnostics.screen_rule.as_deref(),
            Some("permission_prompt")
        );
        assert_eq!(
            meta.diagnostics
                .manifest
                .as_ref()
                .map(|manifest| manifest.source.label()),
            Some("builtin")
        );
        assert!(meta.diagnostics.visible_blocker);
        assert!(meta.diagnostics.integration.is_none());
    }

    #[test]
    fn diagnostics_explain_the_visible_blocker_override() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"booting", 1000);
        tracker.observe_screen(
            &screen(&[
                "Do you want to proceed?",
                "❯ 1. Yes",
                "  2. No",
                "esc to cancel · tab to amend",
            ]),
            1100,
        );
        tracker.feed(b"\x1b]7501;{\"state\":\"working\"}\x07", 1200);
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Blocked);
        assert_eq!(meta.diagnostics.reason, StatusReason::VisibleBlocker);
        assert_eq!(
            meta.diagnostics.integration,
            Some(SessionStatus::Working),
            "the live integration report stays visible as evidence"
        );
        assert_eq!(meta.diagnostics.integration_age_ms, Some(0));
    }

    #[test]
    fn diagnostics_changes_are_observable_without_a_status_change() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"booting", 1000);
        tracker.observe_screen(
            &screen(&[
                "Do you want to proceed?",
                "❯ 1. Yes",
                "  2. No",
                "esc to cancel · tab to amend",
            ]),
            1100,
        );
        // A different blocked rule keeps the status but changes the evidence.
        let change = tracker.observe_screen(
            &screen(&[
                "Pick an option",
                "❯ A. First",
                "  B. Second",
                "enter to select · esc to cancel",
            ]),
            1200,
        );
        assert!(!change.status, "the status must stay blocked");
        assert!(change.diagnostics, "the rule change must be observable");
        assert_eq!(
            tracker.snapshot().diagnostics.screen_rule.as_deref(),
            Some("blocked_form")
        );
    }

    #[test]
    fn diagnostics_explain_the_generic_heuristic() {
        let mut tracker = StatusTracker::new("shell", 0);
        tracker.feed(b"hello", 1000);
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Working);
        assert_eq!(meta.diagnostics.reason, StatusReason::Heuristic);
        assert!(!meta.diagnostics.has_manifest);
        assert!(meta.diagnostics.screen_rule.is_none());
    }

    #[test]
    fn visible_blocker_overrides_a_non_blocked_integration_report() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"booting", 1000);
        tracker.observe_screen(
            &screen(&[
                "Do you want to proceed?",
                "❯ 1. Yes",
                "  2. No",
                "esc to cancel · tab to amend",
            ]),
            1100,
        );
        assert_eq!(tracker.snapshot().status, SessionStatus::Blocked);

        // The screen still shows the approval dialog, so a stale "working"
        // report cannot hide it.
        tracker.feed(b"\x1b]7501;{\"state\":\"working\"}\x07", 1200);
        assert_eq!(tracker.snapshot().status, SessionStatus::Blocked);

        // Once the dialog is gone, the integration report wins again.
        tracker.observe_screen(&screen(&["no known ui"]), 1300);
        tracker.feed(b"\x1b]7501;{\"state\":\"working\"}\x07", 1400);
        assert_eq!(tracker.snapshot().status, SessionStatus::Working);
    }

    #[test]
    fn working_to_plain_idle_is_held_briefly() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"booting", 1000);
        tracker.observe_screen(&screen(&["⏵⏵ esc to interrupt"]), 1100);
        assert_eq!(tracker.snapshot().status, SessionStatus::Working);

        // No prompt box and no blocker: hold the transition for confirmation.
        tracker.observe_screen(&screen(&["settling"]), 1200);
        assert_eq!(tracker.snapshot().status, SessionStatus::Working);
        // The actor keeps sampling while this is pending, even if the
        // terminal generation does not change.
        assert!(tracker.needs_idle_confirmation());
        // The actor tick must not release the hold between observations.
        tracker.tick(1210);
        assert_eq!(tracker.snapshot().status, SessionStatus::Working);
        tracker.observe_screen(&screen(&["settling"]), 1300);
        assert_eq!(tracker.snapshot().status, SessionStatus::Working);
        tracker.observe_screen(&screen(&["settling"]), 1400);
        assert_eq!(tracker.snapshot().status, SessionStatus::Idle);
        assert!(!tracker.needs_idle_confirmation());
    }

    #[test]
    fn agent_without_a_manifest_keeps_the_generic_heuristic() {
        let mut tracker = StatusTracker::new("aider", 0);
        tracker.set_agent(
            Some(AgentRef::new("aider", "Aider", "aider", "#8bd49c")),
            None,
        );
        tracker.feed(b"Continue? [y/N]\n", 1000);
        tracker.observe_screen(&screen(&["Continue? [y/N]"]), 1100);
        tracker.tick(4000);
        assert_eq!(tracker.snapshot().status, SessionStatus::Waiting);
    }

    #[test]
    fn no_applicable_manifest_is_unknown_not_idle() {
        let mut tracker = StatusTracker::new("versioned", 0);
        tracker.set_agent(
            Some(
                AgentRef::new("versioned", "Versioned", "versioned", "#8bd49c")
                    .with_version(Some("9.0.0".to_string())),
            ),
            None,
        );
        tracker.screen_profile = false;
        tracker.manifest_unavailable = true;
        tracker.diagnostics.manifest_issue =
            Some("no manifest applies to client version 9.0.0".to_string());
        tracker.tick(100);
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Unknown);
        assert_eq!(meta.diagnostics.reason, StatusReason::NoApplicableManifest);
    }

    #[test]
    fn osc7501_sets_state_and_task() {
        let mut tracker = StatusTracker::new("claude", 0);
        let change = tracker.feed(
            b"\x1b]7501;{\"state\":\"working\",\"task\":\"editing\"}\x07",
            500,
        );
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Working);
        assert_eq!(meta.task.as_deref(), Some("editing"));
        assert!(change.status);
    }

    #[test]
    fn wait_then_blocked_then_input() {
        let mut tracker = StatusTracker::new("agent", 0);
        tracker.feed(b"Continue? [y/N]\n", 1000);
        tracker.tick(4000);
        assert_eq!(tracker.snapshot().status, SessionStatus::Waiting);
        tracker.tick(47_000);
        assert_eq!(tracker.snapshot().status, SessionStatus::Blocked);
        tracker.input(48_000);
        assert_eq!(tracker.snapshot().status, SessionStatus::Working);
    }

    #[test]
    fn exit_codes() {
        let mut tracker = StatusTracker::new("shell", 0);
        tracker.feed(b"hello\n", 10);
        tracker.tick(100);
        tracker.exit(Some(0), 200, false);
        assert_eq!(tracker.snapshot().status, SessionStatus::Exited);

        let mut tracker = StatusTracker::new("shell", 0);
        tracker.feed(b"hello\n", 10);
        tracker.tick(100);
        tracker.exit(Some(7), 200, false);
        assert_eq!(tracker.snapshot().status, SessionStatus::Error);

        let mut tracker = StatusTracker::new("shell", 0);
        tracker.feed(b"hello\n", 10);
        tracker.exit(None, 200, true);
        assert_eq!(tracker.snapshot().status, SessionStatus::Exited);
    }

    #[test]
    fn exit_clears_the_screen_evidence() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"booting", 1000);
        tracker.observe_screen(
            &screen(&[
                "Do you want to proceed?",
                "❯ 1. Yes",
                "  2. No",
                "esc to cancel · tab to amend",
            ]),
            1100,
        );
        assert_eq!(tracker.snapshot().status, SessionStatus::Blocked);

        tracker.exit(Some(0), 1200, false);
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Exited);
        assert!(!meta.diagnostics.visible_blocker);
        assert!(!meta.diagnostics.visible_working);
        assert!(!meta.diagnostics.visible_idle);
        assert!(meta.diagnostics.screen_rule.is_none());
        assert_eq!(meta.diagnostics.reason, StatusReason::Exited);
    }

    #[test]
    fn repeating_the_same_agent_keeps_the_screen_state() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"booting", 1000);
        tracker.observe_screen(
            &screen(&[
                "Do you want to proceed?",
                "❯ 1. Yes",
                "  2. No",
                "esc to cancel · tab to amend",
            ]),
            1100,
        );
        let before = tracker.snapshot();
        assert_eq!(before.status, SessionStatus::Blocked);

        // The process watcher re-reports the same agent on every poll.
        tracker.set_agent(Some(claude_agent()), None);
        let after = tracker.snapshot();
        assert_eq!(after.status, before.status);
        assert_eq!(
            after.diagnostics.screen_rule,
            before.diagnostics.screen_rule
        );
        assert!(after.diagnostics.visible_blocker);
    }

    #[test]
    fn osc_split_across_chunks() {
        let mut tracker = StatusTracker::new("agent", 0);
        tracker.feed(b"\x1b]7501;{\"state\":\"thi", 100);
        tracker.feed(b"nking\",\"task\":\"plan\"}\x1b\\", 120);
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Thinking);
        assert_eq!(meta.task.as_deref(), Some("plan"));
    }

    #[test]
    fn osc7501_task_drops_control_characters() {
        let mut tracker = StatusTracker::new("agent", 0);
        tracker.feed(
            b"\x1b]7501;{\"state\":\"working\",\"task\":\"a\\u0007b\\nc\"}\x1b\\",
            100,
        );
        assert_eq!(tracker.snapshot().task.as_deref(), Some("abc"));
    }

    #[test]
    fn title_is_sanitized() {
        let mut tracker = StatusTracker::new("shell", 0);
        tracker.feed(b"\x1b]0;bad\x01 title\x07", 10);
        assert_eq!(tracker.snapshot().title.as_deref(), Some("bad title"));
    }

    #[test]
    fn unrelated_output_does_not_clear_a_pending_wait() {
        let mut tracker = StatusTracker::new("agent", 0);
        tracker.feed(b"[y/N]\n", 1000);
        tracker.tick(4000);
        assert_eq!(tracker.snapshot().status, SessionStatus::Waiting);

        // A progress line without a question must not cancel the latch; before
        // the fix any non-empty chunk recomputed `waiting` and effectively
        // shrank the five-minute window to one chunk.
        tracker.feed(b"still compiling...\n", 4100);
        tracker.tick(7000);
        assert_eq!(tracker.snapshot().status, SessionStatus::Waiting);
    }

    #[test]
    fn osc133_prompt_clears_waiting() {
        let mut tracker = StatusTracker::new("agent", 0);
        tracker.feed(b"[y/N]\n", 1000);
        tracker.tick(4000);
        assert_eq!(tracker.snapshot().status, SessionStatus::Waiting);
        tracker.feed(b"\x1b]133;A\x07", 4200);
        tracker.tick(5000);
        assert_ne!(tracker.snapshot().status, SessionStatus::Waiting);
    }

    #[test]
    fn activity_buckets_shift() {
        let mut tracker = StatusTracker::new("shell", 0);
        tracker.feed(b"abc", 500);
        assert_eq!(tracker.snapshot().activity[47], 3);
        tracker.tick(10_500);
        assert_eq!(tracker.snapshot().activity[47], 0);
        assert_eq!(tracker.snapshot().activity[37], 3);
    }

    #[test]
    fn strip_ansi_removes_sequences() {
        assert_eq!(
            strip_ansi("\x1b[31mred\x1b[0m \x1b]0;title\x07ok"),
            "red ok"
        );
    }

    fn osc7501(body: &str) -> Vec<u8> {
        format!("\x1b]7501;{body}\x1b\\").into_bytes()
    }

    #[test]
    fn canonical_records_take_priority_over_manifest_and_blocker_overrides() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"booting", 1000);
        tracker.observe_screen(&screen(&["──────────", "❯ ", "──────────"]), 1100);
        assert_eq!(tracker.snapshot().status, SessionStatus::Idle);

        // A live canonical report for the attributed agent beats the manifest
        // screen even while that screen still looks idle.
        let change = tracker.feed(
            &osc7501(
                "state=working:progress=40:app=codex:title=VVMgRWFzdA==:msg=UHVzaGluZyBpbWFnZQ==",
            ),
            1200,
        );
        assert!(change.status);
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Working);
        assert_eq!(meta.diagnostics.reason, StatusReason::ProgramStatus);
        assert_eq!(
            meta.diagnostics
                .program_status
                .as_ref()
                .map(|record| (record.id.as_str(), record.record.state)),
            Some(("", program_status::ProgramState::Working))
        );
        assert!(meta.diagnostics.integration.is_none());
        assert_eq!(meta.diagnostics.program_status_age_ms, Some(0));
        assert_eq!(meta.program_status.len(), 1);
        assert_eq!(meta.program_status[0].record.progress, Some(40));
        assert_eq!(meta.program_status[0].record.app.as_deref(), Some("codex"));
        assert_eq!(
            meta.program_status[0].record.title.as_deref(),
            Some("US East")
        );
        assert_eq!(
            meta.program_status[0].record.msg.as_deref(),
            Some("Pushing image")
        );

        // A visible approval UI still overrides a non-blocked canonical report.
        tracker.observe_screen(
            &screen(&[
                "Do you want to proceed?",
                "❯ 1. Yes",
                "  2. No",
                "esc to cancel · tab to amend",
            ]),
            1300,
        );
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Blocked);
        assert_eq!(meta.diagnostics.reason, StatusReason::VisibleBlocker);
        assert_eq!(
            meta.diagnostics
                .program_status
                .as_ref()
                .map(|record| record.record.state),
            Some(program_status::ProgramState::Working)
        );

        // A canonical blocked report stays authoritative and reports its kind.
        tracker.feed(
            &osc7501("state=blocked:kind=permission:app=codex:msg=QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/"),
            1400,
        );
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Blocked);
        assert_eq!(meta.diagnostics.reason, StatusReason::ProgramStatus);
        let pending = &meta.pending_interactions;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "");
        assert_eq!(pending[0].kind, Some(program_status::Kind::Permission));
        assert_eq!(pending[0].app.as_deref(), Some("codex"));
        assert_eq!(
            pending[0].msg.as_deref(),
            Some("Apply 3 to add, 1 to change, 0 to destroy?")
        );

        // Once the dialog is gone the canonical report still wins over a
        // manifest working screen.
        tracker.feed(&osc7501("state=working"), 1500);
        tracker.observe_screen(&screen(&["⏵⏵ esc to interrupt"]), 1600);
        assert_eq!(tracker.snapshot().status, SessionStatus::Working);
        assert_eq!(
            tracker.snapshot().diagnostics.reason,
            StatusReason::ProgramStatus
        );
    }

    #[test]
    fn unattributed_canonical_reports_do_not_drive_status_latch_or_pending() {
        let mut tracker = StatusTracker::new("shell", 0);
        tracker.feed(&osc7501("state=blocked:kind=permission:msg=QXBwbHk/"), 1000);
        let meta = tracker.snapshot();
        assert!(meta.agent.is_none());
        assert!(meta.diagnostics.program_status.is_none());
        assert!(meta.pending_interactions.is_empty());
        assert!(!meta.finished_unread, "no forged latch");
        assert!(tracker.pending_interactions().is_empty());
        assert_eq!(
            tracker.program_status().len(),
            1,
            "the record is still stored for diagnostics"
        );
        // The generic heuristic is what drives the pane, not the report.
        tracker.tick(5_000);
        assert_eq!(tracker.snapshot().status, SessionStatus::Thinking);
        assert_eq!(
            tracker.snapshot().diagnostics.reason,
            StatusReason::Heuristic
        );

        let mut done = StatusTracker::new("shell", 0);
        done.feed(&osc7501("state=done:msg=VXBncmFkZWQgMTIgcGFja2FnZXM"), 1000);
        assert!(!done.snapshot().finished_unread);
        assert_eq!(done.program_status().len(), 1);
    }

    #[test]
    fn canonical_reports_have_no_ttl_and_legacy_json_keeps_its_eight_seconds() {
        let mut canonical = StatusTracker::new("claude", 0);
        canonical.set_agent(Some(claude_agent()), None);
        canonical.feed(&osc7501("state=working"), 1000);
        assert_eq!(canonical.snapshot().status, SessionStatus::Working);
        canonical.tick(9_500);
        assert_eq!(
            canonical.snapshot().status,
            SessionStatus::Working,
            "canonical working must not expire after 8 seconds"
        );
        assert_eq!(
            canonical.snapshot().diagnostics.reason,
            StatusReason::ProgramStatus
        );
        canonical.tick(200_000);
        assert_eq!(canonical.snapshot().status, SessionStatus::Working);

        let mut legacy = StatusTracker::new("claude", 0);
        legacy.set_agent(Some(claude_agent()), None);
        legacy.feed(b"\x1b]7501;{\"state\":\"working\"}\x07", 1000);
        assert_eq!(legacy.snapshot().status, SessionStatus::Working);
        assert_eq!(
            legacy.snapshot().diagnostics.reason,
            StatusReason::Integration
        );
        legacy.tick(9001);
        let meta = legacy.snapshot();
        assert_ne!(meta.status, SessionStatus::Working);
        assert_eq!(meta.diagnostics.reason, StatusReason::IdleFallback);
        assert!(meta.diagnostics.integration.is_none());
    }

    #[test]
    fn canonical_done_latches_finished_unread_until_mark_seen() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(&osc7501("state=working"), 1000);
        assert_eq!(tracker.snapshot().status, SessionStatus::Working);

        tracker.feed(&osc7501("state=done:msg=VXBncmFkZWQgMTIgcGFja2FnZXM"), 1200);
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Idle);
        assert!(meta.finished_unread, "done is a finished, unread result");
        assert_eq!(
            tracker
                .diagnostics
                .program_status
                .as_ref()
                .map(|r| r.record.state),
            Some(program_status::ProgramState::Done)
        );

        // Marking seen clears both the latch and the done record.
        let change = tracker.mark_seen();
        assert!(change.finished);
        assert!(change.program_status);
        let meta = tracker.snapshot();
        assert!(!meta.finished_unread);
        assert!(meta.program_status.is_empty());
        assert!(
            !tracker.mark_seen().finished,
            "acknowledging twice is a no-op"
        );

        // A done report on a pane that never passed through working still
        // latches; a new turn clears the latch.
        let mut idle = StatusTracker::new("claude", 0);
        idle.set_agent(Some(claude_agent()), None);
        idle.feed(&osc7501("state=done"), 500);
        assert!(idle.snapshot().finished_unread);
        idle.feed(&osc7501("state=working"), 600);
        assert!(!idle.snapshot().finished_unread);
        assert_eq!(idle.snapshot().status, SessionStatus::Working);

        // Typing into the pane acknowledges a finished result and must not
        // let the stale done record re-latch it on the next evaluation.
        let mut typed = StatusTracker::new("claude", 0);
        typed.set_agent(Some(claude_agent()), None);
        typed.feed(&osc7501("state=done"), 500);
        assert!(typed.snapshot().finished_unread);
        let change = typed.input(600);
        assert!(change.finished);
        assert!(change.program_status);
        assert!(!typed.snapshot().finished_unread);
        let meta = typed.snapshot();
        assert!(meta.program_status.is_empty());
        assert!(meta.diagnostics.program_status.is_none());
        typed.tick(700);
        let meta = typed.snapshot();
        assert!(
            meta.program_status.is_empty(),
            "the acknowledged done record is not re-latched"
        );
        assert!(meta.diagnostics.program_status.is_none());
    }

    #[test]
    fn canonical_lifecycle_prompt_exit_reset_and_clear() {
        // A new shell prompt drops live reports and keeps done/error.
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(&osc7501("state=working"), 1000);
        tracker.feed(b"\x1b]133;A\x07", 1100);
        assert!(tracker.snapshot().program_status.is_empty());
        assert_ne!(
            tracker.snapshot().diagnostics.reason,
            StatusReason::ProgramStatus
        );

        tracker.feed(&osc7501("state=done"), 1200);
        assert!(tracker.snapshot().finished_unread);
        tracker.feed(b"\x1b]133;A\x07", 1300);
        let meta = tracker.snapshot();
        assert_eq!(meta.program_status.len(), 1, "prompt keeps done");
        assert_eq!(meta.diagnostics.reason, StatusReason::ProgramStatus);
        assert!(meta.finished_unread);

        // `clear` by id cascades to children; without id clears everything.
        let mut records = StatusTracker::new("claude", 0);
        records.set_agent(Some(claude_agent()), None);
        records.feed(&osc7501("state=working:id=us-east"), 100);
        records.feed(&osc7501("state=blocked:kind=question:id=us-east/push"), 110);
        records.feed(&osc7501("state=done:id=us-easter"), 120);
        records.feed(&osc7501("state=clear:id=us-east"), 130);
        let ids: Vec<String> = records
            .program_status()
            .into_iter()
            .map(|record| record.id)
            .collect();
        assert_eq!(ids, ["us-easter"]);
        records.feed(&osc7501("state=clear"), 140);
        assert!(records.program_status().is_empty());

        // A full terminal reset (`ESC c`) clears records and status evidence;
        // process exit does the same.
        let mut reset = StatusTracker::new("claude", 0);
        reset.set_agent(Some(claude_agent()), None);
        reset.feed(&osc7501("state=blocked:kind=auth"), 100);
        assert_eq!(reset.snapshot().status, SessionStatus::Blocked);
        reset.feed(b"\x1bc", 200);
        assert!(reset.program_status().is_empty());
        assert!(reset.snapshot().diagnostics.program_status.is_none());
        assert_ne!(reset.snapshot().status, SessionStatus::Blocked);

        let mut exited = StatusTracker::new("claude", 0);
        exited.set_agent(Some(claude_agent()), None);
        exited.feed(&osc7501("state=blocked:kind=auth"), 100);
        exited.exit(Some(0), 200, false);
        let meta = exited.snapshot();
        assert_eq!(meta.status, SessionStatus::Exited);
        assert!(meta.program_status.is_empty());
        assert!(meta.pending_interactions.is_empty());
        assert!(meta.diagnostics.program_status.is_none());
    }

    #[test]
    fn osc_9_4_maps_to_root_until_canonical_7501_and_reset_reenables_it() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"\x1b]9;4;1;40\x07", 1000);
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Working);
        assert_eq!(meta.diagnostics.reason, StatusReason::ProgramStatus);
        assert_eq!(meta.program_status.len(), 1);
        assert_eq!(meta.program_status[0].id, "");
        assert_eq!(meta.program_status[0].record.progress, Some(40));

        tracker.feed(b"\x1b]9;4;4;30\x07", 1100);
        assert_eq!(
            tracker.snapshot().program_status[0].record.progress,
            Some(30)
        );
        tracker.feed(b"\x1b]9;4;3\x07", 1200);
        assert_eq!(tracker.snapshot().program_status[0].record.progress, None);
        tracker.feed(b"\x1b]9;4;2;9\x07", 1300);
        assert_eq!(tracker.snapshot().status, SessionStatus::Error);
        tracker.feed(b"\x1b]9;4;0\x07", 1400);
        assert!(tracker.snapshot().program_status.is_empty());

        // A canonical report disables OSC 9;4 until a full reset.
        tracker.feed(&osc7501("state=idle"), 1500);
        tracker.feed(b"\x1b]9;4;1;50\x07", 1600);
        assert_eq!(
            tracker.snapshot().program_status[0].record.state,
            program_status::ProgramState::Idle
        );
        tracker.feed(b"\x1bc", 1700);
        assert!(tracker.snapshot().program_status.is_empty());
        tracker.feed(b"\x1b]9;4;1;20\x07", 1800);
        assert_eq!(
            tracker.snapshot().program_status[0].record.state,
            program_status::ProgramState::Working
        );
        assert_eq!(
            tracker.snapshot().program_status[0].record.progress,
            Some(20)
        );
    }

    #[test]
    fn query_is_answered_once_per_query_without_changing_state() {
        let mut tracker = StatusTracker::new("shell", 0);
        assert!(tracker.reply().is_none());
        let change = tracker.feed(b"\x1b]7501;?\x1b\\", 100);
        assert!(!change.program_status);
        assert_eq!(
            tracker.reply(),
            Some(program_status::REPLY.as_bytes().to_vec())
        );
        assert!(tracker.reply().is_none());

        tracker.feed(b"\x1b]7501;?\x07\x1b]7501;?\x1b\\", 200);
        let replies = tracker.reply().expect("two pending queries");
        assert_eq!(
            replies,
            program_status::REPLY.repeat(2).into_bytes(),
            "one reply per query in order"
        );
        assert!(tracker.reply().is_none());
        assert!(tracker.program_status().is_empty());
    }

    #[test]
    fn diagnostics_distinguish_canonical_source_and_debounce_unchanged_evidence() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"booting", 1000);
        tracker.observe_screen(&screen(&["──────────", "❯ ", "──────────"]), 1100);
        assert_eq!(
            tracker.snapshot().diagnostics.reason,
            StatusReason::ScreenManifest
        );

        let change = tracker.feed(&osc7501("state=working:progress=10"), 1200);
        assert!(change.diagnostics);
        let meta = tracker.snapshot();
        assert!(meta.diagnostics.has_manifest);
        assert_eq!(meta.diagnostics.reason, StatusReason::ProgramStatus);
        assert_eq!(
            meta.diagnostics
                .program_status
                .as_ref()
                .map(|record| record.record.progress),
            Some(Some(10))
        );
        assert!(meta.diagnostics.integration.is_none());

        // Re-reporting the same shown record and ticking only advances the
        // age, which must not become a metadata event.
        assert!(
            !tracker
                .feed(&osc7501("state=working:progress=10"), 1300)
                .diagnostics
        );
        let change = tracker.tick(1800);
        assert!(!change.diagnostics);
        assert_eq!(
            tracker.snapshot().diagnostics.program_status_age_ms,
            Some(600)
        );
    }

    #[test]
    fn invalid_canonical_sequence_is_dropped_whole_not_turned_into_a_task() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.set_agent(Some(claude_agent()), None);
        tracker.feed(b"booting", 1000);
        tracker.feed(&osc7501("state=working"), 1100);
        assert_eq!(tracker.snapshot().status, SessionStatus::Working);

        tracker.feed(&osc7501("state=sleeping"), 1200);
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Working);
        assert!(meta.task.is_none());
        assert_eq!(
            meta.program_status[0].record.state,
            program_status::ProgramState::Working
        );

        tracker.feed(&osc7501("state=done:msg=A"), 1300);
        assert_eq!(
            tracker.snapshot().program_status[0].record.state,
            program_status::ProgramState::Working,
            "bad base64 drops the whole sequence"
        );
    }

    #[test]
    fn canonical_records_can_arrive_before_process_attribution() {
        let mut tracker = StatusTracker::new("claude", 0);
        tracker.feed(&osc7501("state=working:id=build"), 100);
        tracker.tick(5_000);
        assert_eq!(tracker.snapshot().status, SessionStatus::Thinking);
        let change = tracker.set_agent(Some(claude_agent()), None);
        assert!(change.status);
        assert_eq!(tracker.snapshot().status, SessionStatus::Working);
        assert_eq!(
            tracker.snapshot().diagnostics.reason,
            StatusReason::ProgramStatus
        );
    }
}
