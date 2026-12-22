//! Program Status Protocol rev 0.4 (OSC 7501).
//!
//! This module is pure logic: it parses the `key=value:key=value` payload a
//! program reports, validates every limit of the specification, and keeps the
//! per-identifier record tree with its lifecycle (`report`, `clear`, `prompt`,
//! `seen`, `reset`) and the OSC 9;4 fallback mapped onto the root record.
//!
//! Unknown or unattributed programs are a concern for the status tracker; this
//! layer only says what the terminal received.

use base64::Engine;
use base64::alphabet::STANDARD;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

/// What a program says it is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

impl ProgramState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Error => "error",
        }
    }
}

/// What a blocked program is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Permission,
    Question,
    Auth,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

/// A record as the last report for its id left it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub state: ProgramState,
    pub kind: Option<Kind>,
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

/// A checked OSC 7501 sequence. An empty id names the root record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Report(String, Record),
    /// Drops the record at the id and every record under it; with no id, all.
    Clear(Option<String>),
    /// Asks which states and kinds the terminal accepts.
    Query,
}

/// The query reply: every state and kind this terminal accepts.
pub const REPLY: &str =
    "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

/// Specification limits: whole sequence, key, app, id, id segment and depth.
const SEQUENCE: usize = 4096;
const KEY: usize = 16;
const APP: usize = 32;
const ID: usize = 128;
const SEGMENT: usize = 32;
const LEVELS: usize = 8;

/// Encoded and decoded byte limits for the base64 text fields.
const TITLE_ENCODED: usize = 256;
const TITLE_DECODED: usize = 192;
const MSG_ENCODED: usize = 2732;
const MSG_DECODED: usize = 2048;

/// Records a terminal keeps; past the cap the least recently updated goes.
pub const RECORDS: usize = 256;

/// Standard base64 with optional padding, as the protocol allows.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// One stored record with its identifier, as exposed to upper layers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramRecord {
    pub id: String,
    pub record: Record,
}

/// A blocked interaction a program is waiting on, derived from a blocked
/// record. The app falls back to the nearest ancestor's app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingInteraction {
    pub id: String,
    pub kind: Option<Kind>,
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

/// A program's progress report through OSC 9;4 (ConEmu/Windows Terminal).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Set(Option<u8>),
    Pause(Option<u8>),
    Indeterminate,
    Error(Option<u8>),
    Remove,
}

/// Parse the body after `7501;`. `length` is the number of bytes from `ESC ]`
/// through the terminating `BEL` or `ESC \`. A sequence that breaks any rule is
/// dropped whole and logged.
pub fn read(body: &[u8], length: usize) -> Option<Status> {
    parse(body, length)
        .inspect_err(|why| log::warn!("OSC 7501 dropped: {why}"))
        .ok()
}

/// Bytes the specification allows in any value.
fn valued(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"_.,+/=-".contains(&byte)
}

/// Bytes the specification allows in an id segment or an app name.
fn named(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"_.+-".contains(&byte)
}

fn parse(body: &[u8], length: usize) -> Result<Status, String> {
    if length > SEQUENCE {
        return Err(format!("{length} bytes, over {SEQUENCE}"));
    }
    if body.trim_ascii() == b"?" {
        return Ok(Status::Query);
    }
    // Every pair is validated, even when a later pair for the same key wins.
    let (mut state, mut id, mut kind, mut progress, mut app, mut title, mut msg) =
        (None, None, None, None, None, None, None);
    for pair in body.split(|&byte| byte == b':') {
        // A malformed pair is skipped: no `=`, no key, or a byte outside the
        // allowed set.
        let Some(at) = pair.iter().position(|&byte| byte == b'=') else {
            continue;
        };
        let (key, value) = (pair[..at].trim_ascii(), pair[at + 1..].trim_ascii());
        if key.is_empty()
            || !key.iter().all(u8::is_ascii_lowercase)
            || !value.iter().all(|&byte| valued(byte))
        {
            continue;
        }
        if key.len() > KEY {
            return Err(format!("a key over {KEY} bytes"));
        }
        let value = String::from_utf8(value.to_vec()).expect("ASCII");
        match key {
            b"state" => state = Some(value),
            b"id" => id = Some(parse_id(&value)?),
            b"kind" => kind = Some(value),
            b"progress" => progress = Some(value),
            b"app" if value.len() > APP => return Err(format!("an app over {APP} bytes")),
            b"app" => app = Some(value),
            b"title" => title = Some(text(&value, "title", TITLE_ENCODED, TITLE_DECODED)?),
            b"msg" => msg = Some(text(&value, "msg", MSG_ENCODED, MSG_DECODED)?),
            _ => {}
        }
    }
    let state = match state.as_deref().ok_or("no state")? {
        "idle" => ProgramState::Idle,
        "working" => ProgramState::Working,
        "done" => ProgramState::Done,
        "blocked" => ProgramState::Blocked,
        "error" => ProgramState::Error,
        "clear" => return Ok(Status::Clear(id)),
        other => return Err(format!("state {other} is not in the specification")),
    };
    let kind = match (state, kind.as_deref()) {
        (ProgramState::Blocked, Some("permission")) => Some(Kind::Permission),
        (ProgramState::Blocked, Some("question")) => Some(Kind::Question),
        (ProgramState::Blocked, Some("auth")) => Some(Kind::Auth),
        _ => None,
    };
    let progress = match state {
        ProgramState::Working | ProgramState::Blocked => progress
            .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|value| value.parse::<u8>().ok())
            .filter(|&value| value <= 100),
        _ => None,
    };
    let app = app.filter(|app| !app.is_empty() && app.bytes().all(named));
    let record = Record {
        state,
        kind,
        progress,
        app,
        title,
        msg,
    };
    Ok(Status::Report(id.unwrap_or_default(), record))
}

/// An id that keeps to the grammar and limits of the specification.
fn parse_id(value: &str) -> Result<String, String> {
    let segments: Vec<&str> = value.split('/').collect();
    let fits = value.len() <= ID
        && segments.len() <= LEVELS
        && segments
            .iter()
            .all(|segment| (1..=SEGMENT).contains(&segment.len()) && segment.bytes().all(named));
    if fits {
        Ok(value.to_string())
    } else {
        Err(format!("id {value} is not in the specification"))
    }
}

/// Decode a base64 single-line UTF-8 field within its encoded and decoded
/// limits, rejecting control characters.
fn text(value: &str, key: &str, encoded: usize, decoded: usize) -> Result<String, String> {
    if value.len() > encoded {
        return Err(format!("a {key} over {encoded} bytes"));
    }
    let bytes = BASE64
        .decode(value)
        .map_err(|error| format!("{key} is not base64: {error}"))?;
    if bytes.len() > decoded {
        return Err(format!("a {key} over {decoded} bytes decoded"));
    }
    let text = String::from_utf8(bytes).map_err(|_| format!("{key} is not UTF-8"))?;
    if text.chars().any(char::is_control) {
        return Err(format!("{key} holds a control character"));
    }
    Ok(text)
}

/// Per-terminal canonical records by id, plus the OSC 9;4 fallback flag.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Records {
    /// `(id, record, last-updated clock)`, in first-reported order.
    list: Vec<(String, Record, u64)>,
    clock: u64,
    /// A program has reported through OSC 7501 since the last full reset, so
    /// OSC 9;4 no longer maps onto the root record.
    reported: bool,
}

impl Records {
    /// Replace the record at `id` whole.
    pub fn report(&mut self, id: impl Into<String>, record: Record) {
        self.reported = true;
        self.put(id.into(), record);
    }

    /// A program's clear: drop the record at `id` and every one under it;
    /// with no id, drop all records.
    pub fn clear(&mut self, id: Option<&str>) {
        self.reported = true;
        match id {
            None => self.list.clear(),
            Some(id) => {
                let under = format!("{id}/");
                self.list
                    .retain(|(at, ..)| at != id && !at.starts_with(&under));
            }
        }
    }

    /// A shell prompt discards live reports and keeps done/error until seen.
    pub fn prompt(&mut self) {
        self.list.retain(|(_, record, _)| {
            matches!(record.state, ProgramState::Done | ProgramState::Error)
        });
    }

    /// OSC 9;4 as the root record, until a program reports through OSC 7501.
    pub fn progress(&mut self, progress: Progress) {
        if self.reported {
            log::debug!("status: OSC 9;4 ignored, a program reports through OSC 7501");
            return;
        }
        let root = |state, progress| Record {
            state,
            kind: None,
            progress,
            app: None,
            title: None,
            msg: None,
        };
        match progress {
            Progress::Remove => self.list.retain(|(id, ..)| !id.is_empty()),
            // Paused work is still work; its progress is kept.
            Progress::Set(value) | Progress::Pause(value) => {
                self.put(String::new(), root(ProgramState::Working, value))
            }
            Progress::Indeterminate => self.put(String::new(), root(ProgramState::Working, None)),
            Progress::Error(_) => self.put(String::new(), root(ProgramState::Error, None)),
        }
    }

    /// The user saw the result: done and error records go. Returns whether any
    /// record was removed.
    pub fn seen(&mut self) -> bool {
        let before = self.list.len();
        self.list.retain(|(_, record, _)| {
            !matches!(record.state, ProgramState::Done | ProgramState::Error)
        });
        self.list.len() != before
    }

    /// A full terminal reset: every record goes and OSC 9;4 maps again.
    pub fn reset(&mut self) {
        self.list.clear();
        self.clock = 0;
        self.reported = false;
    }

    fn put(&mut self, id: String, record: Record) {
        self.clock += 1;
        if let Some(entry) = self.list.iter_mut().find(|(at, ..)| *at == id) {
            *entry = (id, record, self.clock);
            return;
        }
        if self.list.len() >= RECORDS {
            let oldest = (0..self.list.len())
                .min_by_key(|&at| self.list[at].2)
                .expect("records");
            let (gone, ..) = self.list.remove(oldest);
            log::debug!("status: record {gone:?} evicted, updated longest ago");
        }
        self.list.push((id, record, self.clock));
    }

    /// The record a row shows, with its id: blocked, else error, working, done
    /// or idle; within a state the record updated last wins.
    pub fn shown(&self) -> Option<(&str, &Record)> {
        [
            ProgramState::Blocked,
            ProgramState::Error,
            ProgramState::Working,
            ProgramState::Done,
            ProgramState::Idle,
        ]
        .into_iter()
        .find_map(|state| {
            self.list
                .iter()
                .filter(|(_, record, _)| record.state == state)
                .max_by_key(|(_, _, at)| *at)
                .map(|(id, record, _)| (id.as_str(), record))
        })
    }

    /// The app of the record at `id`: its own, else its nearest ancestor's,
    /// the root's last.
    pub fn app(&self, id: &str) -> Option<&str> {
        let mut at = id;
        loop {
            let app = self
                .list
                .iter()
                .find(|(name, ..)| name == at)
                .and_then(|(_, record, _)| record.app.as_deref());
            if app.is_some() || at.is_empty() {
                return app;
            }
            at = at.rfind('/').map_or("", |slash| &at[..slash]);
        }
    }

    /// Each record with its id in first-reported order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Record)> {
        self.list
            .iter()
            .map(|(id, record, _)| (id.as_str(), record))
    }

    /// A pure snapshot of all records in first-reported order.
    pub fn snapshot(&self) -> Vec<ProgramRecord> {
        self.iter()
            .map(|(id, record)| ProgramRecord {
                id: id.to_string(),
                record: record.clone(),
            })
            .collect()
    }

    /// Blocked records as pending interactions, most recently updated first.
    pub fn pending_interactions(&self) -> Vec<PendingInteraction> {
        let mut blocked: Vec<&(String, Record, u64)> = self
            .list
            .iter()
            .filter(|(_, record, _)| record.state == ProgramState::Blocked)
            .collect();
        blocked.sort_by_key(|(_, _, at)| std::cmp::Reverse(*at));
        blocked
            .into_iter()
            .map(|(id, record, _)| PendingInteraction {
                id: id.clone(),
                kind: record.kind,
                progress: record.progress,
                app: record
                    .app
                    .clone()
                    .or_else(|| self.app(id).map(str::to_string)),
                title: record.title.clone(),
                msg: record.msg.clone(),
            })
            .collect()
    }

    /// Number of stored records.
    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(text: &[u8]) -> String {
        BASE64.encode(text)
    }

    /// Read `body` as a sequence whose length matches its frame (`ESC ]7501;`
    /// + body + `ST` = body + 9 bytes).
    fn said(body: &[u8]) -> Option<Status> {
        read(body, body.len() + 9)
    }

    fn record(state: ProgramState, app: Option<&str>) -> Record {
        Record {
            state,
            kind: None,
            progress: None,
            app: app.map(str::to_string),
            title: None,
            msg: None,
        }
    }

    fn reported(body: &str) -> Record {
        match said(body.as_bytes()) {
            Some(Status::Report(_, record)) => record,
            other => panic!("{body}: {other:?}"),
        }
    }

    #[test]
    fn spec_examples_read_as_specified() {
        let body = b"state=blocked:kind=permission:app=terraform:msg=QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/";
        let blocked = Record {
            kind: Some(Kind::Permission),
            msg: Some("Apply 3 to add, 1 to change, 0 to destroy?".into()),
            ..record(ProgramState::Blocked, Some("terraform"))
        };
        assert_eq!(said(body), Some(Status::Report(String::new(), blocked)));

        let body =
            b"state=working:id=us-east:title=VVMgRWFzdA==:progress=40:msg=UHVzaGluZyBpbWFnZQ==";
        let working = Record {
            progress: Some(40),
            title: Some("US East".into()),
            msg: Some("Pushing image".into()),
            ..record(ProgramState::Working, None)
        };
        assert_eq!(said(body), Some(Status::Report("us-east".into(), working)));

        let nested = reported("state=blocked:kind=question:id=task/child:app=codex");
        assert_eq!(nested.kind, Some(Kind::Question));
        assert_eq!(nested.app.as_deref(), Some("codex"));

        assert_eq!(
            said(b"state=clear:id=us-east"),
            Some(Status::Clear(Some("us-east".into())))
        );
        assert_eq!(said(b"state=clear"), Some(Status::Clear(None)));
        assert_eq!(said(b"?"), Some(Status::Query));
        assert_eq!(
            reported("state=done:msg=VXBncmFkZWQgMTIgcGFja2FnZXM")
                .msg
                .as_deref(),
            Some("Upgraded 12 packages"),
            "padding is optional"
        );
    }

    #[test]
    fn malformed_pairs_are_skipped_and_the_last_of_a_key_wins() {
        let record =
            reported(" junk : =x : state = idle :Key=v:app=a b:color=red:state=done:app=ok ");
        assert_eq!(record, self::record(ProgramState::Done, Some("ok")));
    }

    #[test]
    fn invalid_sequences_are_dropped_whole() {
        let long = |key: &str, length: usize| format!("state=done:{key}={}", "a".repeat(length));
        let drops = [
            "app=x".to_string(),
            "state=sleeping".into(),
            "state=done:id=".into(),
            "state=done:id=a//b".into(),
            "state=done:id=a/b/c/d/e/f/g/h/i".into(),
            format!("state=done:id={}", "a".repeat(33)),
            format!("state=done:{}=1", "k".repeat(17)),
            long("app", 33),
            long("title", 257),
            long("msg", 2733),
            "state=done:msg=A".into(),
            format!("state=done:msg={}", encoded(b"a\nb")),
            format!("state=done:msg={}", encoded("a\u{85}b".as_bytes())),
            format!("state=done:msg={}", encoded(&[0xff])),
            format!("state=done:title={}", encoded(&[b'a'; 193])),
            format!("state=done:x={}", "a".repeat(4096 - 9 - 12)),
        ];
        for body in drops {
            assert_eq!(said(body.as_bytes()), None, "{body}");
        }
        assert!(said(format!("state=done:x={}", "a".repeat(4096 - 9 - 14)).as_bytes()).is_some());
    }

    #[test]
    fn sequence_limit_counts_from_osc_through_st() {
        assert_eq!(read(b"state=done", 4097), None);
        assert!(read(b"state=done", 4096).is_some());
    }

    #[test]
    fn kind_progress_and_app_count_only_where_valid() {
        let done = reported("state=done:kind=auth:progress=5");
        assert_eq!((done.kind, done.progress), (None, None));
        let blocked = reported("state=blocked:kind=nope:progress=101");
        assert_eq!((blocked.kind, blocked.progress), (None, None));
        assert_eq!(reported("state=working:progress=007").progress, Some(7));
        assert_eq!(reported("state=working:progress=+5").progress, None);
        assert_eq!(reported("state=blocked:kind=auth").kind, Some(Kind::Auth));
        assert_eq!(
            reported("state=working:app=a.b+c_d-e").app.as_deref(),
            Some("a.b+c_d-e")
        );
        assert_eq!(reported("state=working:app=a,b").app, None);
    }

    #[test]
    fn every_pair_is_checked_even_when_the_last_of_a_key_wins() {
        let drops = [
            format!("state=done:app={}:app=ok", "a".repeat(33)),
            "state=done:title=A:title=VVMgRWFzdA==".into(),
            "state=done:id=a//b:id=ok".into(),
            format!("state=done:msg={}:msg=b2s=", encoded(b"a\nb")),
            "state=clear:msg=Cg==".into(),
            "state=clear:msg=A".into(),
            format!("state=clear:app={}", "a".repeat(33)),
            "state=clear:id=a//b".into(),
        ];
        for body in drops {
            assert_eq!(said(body.as_bytes()), None, "{body}");
        }
        assert_eq!(reported("state=done:app=x:app=y").app.as_deref(), Some("y"));
    }

    #[test]
    fn records_replace_and_clear_by_id_hierarchy() {
        let mut records = Records::default();
        records.report(String::new(), record(ProgramState::Working, Some("deploy")));
        records.report("us-east", record(ProgramState::Working, None));
        records.report("us-east/push", record(ProgramState::Blocked, None));
        records.report("us-easter", record(ProgramState::Done, Some("other")));
        records.report("us-east", record(ProgramState::Done, None));
        let ids: Vec<&str> = records.list.iter().map(|(id, ..)| id.as_str()).collect();
        assert_eq!(ids, ["", "us-east", "us-east/push", "us-easter"]);
        let east = records
            .list
            .iter()
            .find(|(id, ..)| id == "us-east")
            .map(|(_, record, ..)| record.clone());
        assert_eq!(
            east,
            Some(record(ProgramState::Done, None)),
            "a report replaces its record whole"
        );

        records.clear(Some("us-east"));
        let ids: Vec<&str> = records.list.iter().map(|(id, ..)| id.as_str()).collect();
        assert_eq!(
            ids,
            ["", "us-easter"],
            "clear drops the record and its subtree"
        );
        records.clear(None);
        assert!(records.is_empty());
    }

    #[test]
    fn prompt_keeps_done_and_error_and_reset_clears_everything() {
        let mut records = Records::default();
        for (id, state) in [
            ("a", ProgramState::Idle),
            ("b", ProgramState::Working),
            ("c", ProgramState::Done),
            ("d", ProgramState::Blocked),
            ("e", ProgramState::Error),
        ] {
            records.report(id, record(state, None));
        }
        records.prompt();
        let ids: Vec<&str> = records.list.iter().map(|(id, ..)| id.as_str()).collect();
        assert_eq!(ids, ["c", "e"]);

        records.reset();
        assert!(records.is_empty());
    }

    #[test]
    fn seen_removes_done_and_error_only() {
        let mut records = Records::default();
        records.report("a", record(ProgramState::Done, None));
        records.report("b", record(ProgramState::Error, None));
        records.report("c", record(ProgramState::Working, None));
        assert!(records.seen());
        let ids: Vec<&str> = records.iter().map(|(id, _)| id).collect();
        assert_eq!(ids, ["c"]);
        assert!(!records.seen(), "nothing more to see");
    }

    #[test]
    fn past_the_cap_the_least_recently_updated_record_is_evicted() {
        let mut records = Records::default();
        for at in 0..RECORDS {
            records.report(format!("r{at}"), record(ProgramState::Working, None));
        }
        records.report("r0", record(ProgramState::Done, None));
        records.report("new", record(ProgramState::Working, None));
        assert_eq!(records.len(), RECORDS);
        assert!(
            records.iter().all(|(id, _)| id != "r1"),
            "r1 was updated longest ago"
        );
        assert!(records.iter().any(|(id, _)| id == "r0"));
    }

    #[test]
    fn shown_priority_and_last_update_within_a_state() {
        let mut records = Records::default();
        assert_eq!(records.shown(), None);
        let shown = |records: &Records| {
            records
                .shown()
                .map(|(_, record)| (record.state, record.kind))
        };
        records.report("a", record(ProgramState::Idle, None));
        assert_eq!(shown(&records), Some((ProgramState::Idle, None)));
        records.report("b", record(ProgramState::Done, None));
        assert_eq!(shown(&records), Some((ProgramState::Done, None)));
        records.report("c", record(ProgramState::Working, None));
        assert_eq!(shown(&records), Some((ProgramState::Working, None)));
        records.report("d", record(ProgramState::Error, None));
        assert_eq!(shown(&records), Some((ProgramState::Error, None)));
        let asks = |kind| Record {
            kind: Some(kind),
            ..record(ProgramState::Blocked, None)
        };
        records.report("e", asks(Kind::Auth));
        records.report("f", asks(Kind::Question));
        assert_eq!(
            shown(&records),
            Some((ProgramState::Blocked, Some(Kind::Question)))
        );
        records.report("e", asks(Kind::Auth));
        assert_eq!(
            shown(&records),
            Some((ProgramState::Blocked, Some(Kind::Auth))),
            "the last reported speaks within a state"
        );
    }

    #[test]
    fn app_is_inherited_from_the_nearest_ancestor() {
        let mut records = Records::default();
        records.report("us/east", record(ProgramState::Working, None));
        assert_eq!(records.app("us/east"), None);
        records.report("", record(ProgramState::Working, Some("deploy")));
        records.report("us", record(ProgramState::Working, Some("push")));
        records.report("us/east/a", record(ProgramState::Working, None));
        records.report("eu/west", record(ProgramState::Working, None));
        assert_eq!(
            records.app("us/east/a"),
            Some("push"),
            "past a parent without one"
        );
        assert_eq!(records.app("eu/west"), Some("deploy"), "the root's last");
        assert_eq!(records.app(""), Some("deploy"));
        assert_eq!(
            records.app("usa"),
            Some("deploy"),
            "a sibling's name is no parent"
        );
    }

    #[test]
    fn osc_9_4_maps_to_root_until_a_7501_report() {
        let root = |records: &Records| {
            records
                .list
                .iter()
                .find(|(id, ..)| id.is_empty())
                .map(|(_, record, ..)| (record.state, record.progress))
        };
        let mut records = Records::default();
        records.progress(Progress::Set(Some(40)));
        assert_eq!(root(&records), Some((ProgramState::Working, Some(40))));
        records.progress(Progress::Pause(Some(5)));
        assert_eq!(root(&records), Some((ProgramState::Working, Some(5))));
        records.progress(Progress::Indeterminate);
        assert_eq!(root(&records), Some((ProgramState::Working, None)));
        records.progress(Progress::Error(Some(9)));
        assert_eq!(root(&records), Some((ProgramState::Error, None)));
        records.progress(Progress::Remove);
        assert_eq!(root(&records), None);

        records.report("a", record(ProgramState::Idle, None));
        records.progress(Progress::Set(Some(1)));
        assert_eq!(root(&records), None, "a program reports through OSC 7501");

        records.reset();
        assert!(records.is_empty());
        records.progress(Progress::Set(Some(2)));
        assert_eq!(
            root(&records),
            Some((ProgramState::Working, Some(2))),
            "a full reset re-enables the fallback"
        );
    }

    #[test]
    fn pending_interactions_include_blocked_records_with_effective_app() {
        let mut records = Records::default();
        records.report("", record(ProgramState::Working, Some("codex")));
        records.report(
            "ask",
            Record {
                kind: Some(Kind::Permission),
                msg: Some("Allow?".into()),
                ..record(ProgramState::Blocked, None)
            },
        );
        let pending = records.pending_interactions();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "ask");
        assert_eq!(pending[0].kind, Some(Kind::Permission));
        assert_eq!(pending[0].app.as_deref(), Some("codex"));
        assert_eq!(pending[0].msg.as_deref(), Some("Allow?"));
    }
}
