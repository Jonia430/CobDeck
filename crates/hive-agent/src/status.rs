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

pub const ACTIVITY_BUCKETS: usize = 48;
pub const WAIT_WINDOW_MS: u64 = 5 * 60 * 1000;
pub const BLOCKED_AFTER_MS: u64 = 45_000;
pub const OSC_STATE_TTL_MS: u64 = 8_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    #[default]
    Starting,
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
}

impl MetaChange {
    pub fn changed(self) -> bool {
        self.status || self.title || self.task || self.agent || self.exited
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
    activity: [u64; ACTIVITY_BUCKETS],
    activity_second: u64,
    waiting: bool,
    last_waiting_ms: Option<u64>,
    osc_state: Option<(SessionStatus, u64)>,
    scanner: OscScanner,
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
            activity: [0; ACTIVITY_BUCKETS],
            activity_second: now_ms / 1000,
            waiting: false,
            last_waiting_ms: None,
            osc_state: None,
            scanner: OscScanner::default(),
        }
    }

    pub fn feed(&mut self, data: &[u8], now_ms: u64) -> MetaChange {
        let before = self.status;
        let before_title = self.title.clone();
        let before_task = self.task.clone();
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
                OscEvent::Shell(event) => match event {
                    ShellEvent::Prompt => {
                        self.waiting = false;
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
        if !clean.trim().is_empty() {
            self.waiting = WAIT_PATTERNS.iter().any(|pattern| pattern.is_match(&clean));
            if self.waiting {
                self.last_waiting_ms = Some(now_ms);
            }
        }

        self.evaluate(now_ms);
        MetaChange {
            status: before != self.status,
            title: before_title != self.title,
            task: before_task != self.task,
            agent: false,
            exited: false,
        }
    }

    pub fn tick(&mut self, now_ms: u64) -> MetaChange {
        let before = self.status;
        if self.ended_ms.is_some() {
            return MetaChange::default();
        }
        self.shift_activity(now_ms);
        self.evaluate(now_ms);
        MetaChange {
            status: before != self.status,
            ..MetaChange::default()
        }
    }

    pub fn input(&mut self, now_ms: u64) -> MetaChange {
        let before = self.status;
        if self.ended_ms.is_some() {
            return MetaChange::default();
        }
        self.last_input_ms = Some(now_ms);
        self.waiting = false;
        self.set_status(SessionStatus::Working, now_ms);
        MetaChange {
            status: before != self.status,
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
        self.agent = agent;
        self.agent_source = source;
        MetaChange {
            agent: changed,
            ..MetaChange::default()
        }
    }

    pub fn status(&self) -> SessionStatus {
        self.status
    }

    pub fn started_at(&self) -> Instant {
        self.started_at
    }

    pub fn snapshot(&self) -> SessionMeta {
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
        }
    }

    fn set_status(&mut self, status: SessionStatus, now_ms: u64) {
        if self.status != status {
            self.status = status;
            self.status_since_ms = now_ms;
        }
    }

    fn evaluate(&mut self, now_ms: u64) {
        if self.ended_ms.is_some() {
            return;
        }
        let since_start = now_ms.saturating_sub(self.started_ms);
        if self.bytes_out == 0 && since_start < 2500 {
            self.set_status(SessionStatus::Starting, now_ms);
            return;
        }
        if let Some((state, at)) = self.osc_state {
            if now_ms.saturating_sub(at) < OSC_STATE_TTL_MS {
                self.set_status(state, now_ms);
                return;
            }
        }
        let since_output = self
            .last_output_ms
            .map(|at| now_ms.saturating_sub(at))
            .unwrap_or(since_start);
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
    Shell(ShellEvent),
}

#[derive(Default)]
struct OscScanner {
    buffer: Vec<u8>,
}

impl OscScanner {
    fn feed(&mut self, data: &[u8]) -> Vec<OscEvent> {
        self.buffer.extend_from_slice(data);
        let mut events = Vec::new();
        let mut guard = 0;
        loop {
            guard += 1;
            if guard > 2000 {
                break;
            }
            let Some(start) = find_subsequence(&self.buffer, b"\x1b]") else {
                if self.buffer.len() > 32 {
                    let keep = self.buffer.len() - 16;
                    self.buffer.drain(..keep);
                }
                break;
            };
            if start > 0 {
                self.buffer.drain(..start);
            }
            let bel = find_byte(&self.buffer, 0x07, 2);
            let st = find_subsequence_from(&self.buffer, b"\x1b\\", 2);
            let (end, term_len) = match (bel, st) {
                (Some(bel), Some(st)) if st < bel => (st, 2),
                (Some(bel), _) => (bel, 1),
                (None, Some(st)) => (st, 2),
                (None, None) => {
                    if self.buffer.len() > 8192 {
                        let keep = self.buffer.len() - 2048;
                        self.buffer.drain(..keep);
                    }
                    break;
                }
            };
            let payload = String::from_utf8_lossy(&self.buffer[2..end]).to_string();
            self.buffer.drain(..end + term_len);
            if let Some(event) = parse_osc(&payload) {
                events.push(event);
            }
        }
        events
    }
}

fn parse_osc(payload: &str) -> Option<OscEvent> {
    let (code, rest) = payload.split_once(';').unwrap_or((payload, ""));
    match code {
        "0" | "1" | "2" => {
            let title: String = rest
                .chars()
                .filter(|ch| !ch.is_control())
                .collect::<String>()
                .trim()
                .chars()
                .take(160)
                .collect();
            (!title.is_empty()).then_some(OscEvent::Title(title))
        }
        "7501" => {
            let value: serde_json::Value = match serde_json::from_str(rest) {
                Ok(value) => value,
                Err(_) => {
                    let text = rest.trim();
                    return (!text.is_empty()).then(|| OscEvent::State {
                        state: None,
                        task: Some(text.chars().take(160).collect()),
                    });
                }
            };
            let state = value
                .get("state")
                .or_else(|| value.get("status"))
                .and_then(|value| value.as_str())
                .and_then(map_state);
            let task = value
                .get("task")
                .or_else(|| value.get("label"))
                .and_then(|value| value.as_str())
                .filter(|value| !value.trim().is_empty())
                .map(|value| value.chars().take(160).collect());
            Some(OscEvent::State { state, task })
        }
        "133" => {
            let kind = rest.chars().next()?;
            match kind {
                'A' => Some(OscEvent::Shell(ShellEvent::Prompt)),
                'C' => Some(OscEvent::Shell(ShellEvent::Start)),
                'D' => Some(OscEvent::Shell(ShellEvent::Done)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn map_state(value: &str) -> Option<SessionStatus> {
    match value {
        "working" | "running" | "busy" => Some(SessionStatus::Working),
        "thinking" => Some(SessionStatus::Thinking),
        "waiting" => Some(SessionStatus::Waiting),
        "blocked" => Some(SessionStatus::Blocked),
        "idle" | "done" => Some(SessionStatus::Idle),
        "error" => Some(SessionStatus::Error),
        _ => None,
    }
}

fn find_byte(data: &[u8], byte: u8, from: usize) -> Option<usize> {
    data.get(from..)?
        .iter()
        .position(|candidate| *candidate == byte)
        .map(|index| index + from)
}

fn find_subsequence(data: &[u8], needle: &[u8]) -> Option<usize> {
    find_subsequence_from(data, needle, 0)
}

fn find_subsequence_from(data: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > data.len() || needle.is_empty() {
        return None;
    }
    data[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|index| index + from)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn osc_split_across_chunks() {
        let mut tracker = StatusTracker::new("agent", 0);
        tracker.feed(b"\x1b]7501;{\"state\":\"thi", 100);
        tracker.feed(b"nking\",\"task\":\"plan\"}\x1b\\", 120);
        let meta = tracker.snapshot();
        assert_eq!(meta.status, SessionStatus::Thinking);
        assert_eq!(meta.task.as_deref(), Some("plan"));
    }

    #[test]
    fn title_is_sanitized() {
        let mut tracker = StatusTracker::new("shell", 0);
        tracker.feed(b"\x1b]0;bad\x01 title\x07", 10);
        assert_eq!(tracker.snapshot().title.as_deref(), Some("bad title"));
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
}
