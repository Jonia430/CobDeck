//! Session and terminal wire contract for the M2 authoritative-session model.
//!
//! A server hosts one authoritative [`crate::SessionInfo`] per PTY session;
//! clients attach to it, send input/control, and receive snapshots plus
//! incremental frame deltas. The DTOs here are transport payloads only: they
//! do not parse ANSI, create a terminal, or hold a second grid.
//!
//! # Attach semantics
//!
//! - `session.attach` with `generation` matching the session and
//!   `last_acked_seq` still inside the server's retained delta window is
//!   answered in [`SessionAttachMode::Resume`] mode: `snapshot` is `None` and
//!   `deltas` carries the ordered envelopes `last_acked_seq + 1 ..= seq` so the
//!   client can replay them onto its existing frame.
//! - In every other case (no `generation`, stale generation, or an acked
//!   sequence older than the retention window) the server answers in
//!   [`SessionAttachMode::Snapshot`] mode with the current snapshot and `seq`.
//! - After attach, later frames are pushed on topic [`TOPIC_TERMINAL_DELTA`]
//!   starting at `seq + 1`; session lifecycle and side-channel notifications
//!   are pushed on topic [`TOPIC_SESSION_EVENT`].
//! - A client pane resize alone never resizes the authoritative session; only
//!   an explicit `session.resize` request changes the session's dimensions.
//!   A dimension change invalidates delta continuity, so the server pushes a
//!   fresh snapshot on topic [`TOPIC_TERMINAL_SNAPSHOT`] (payload
//!   [`TerminalSnapshotEnvelope`]) instead of a delta.
//! - `terminal.delta` pushes carry [`TerminalDeltaEnvelope`] payloads;
//!   `session.event` pushes carry [`SessionEventEnvelope`] payloads and the
//!   session's current sequence in the transport envelope `seq`.
//! - `session.input` bytes enter the session's single ordered PTY queue in the
//!   order the server receives them.
//! - `session.set_palette` only tells the authoritative terminal to re-resolve
//!   and recolor its grid for the new palette; it never changes cell contents,
//!   cursor position, or dimensions.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use cob_term_core::{
    CellData, Cursor, CursorShape, Frame, FrameData, FrameDelta, Modes, MouseMode, Palette, Rgb,
    StyleData,
};

use crate::{ErrorCode, ProtocolError};

/// Capability advertised by servers that host session lifecycle RPCs.
pub const CAPABILITY_SESSION: &str = "session";
/// Capability advertised by servers that push terminal frames and deltas.
pub const CAPABILITY_TERMINAL: &str = "terminal";
pub const CAPABILITY_TERMINAL_VIEW: &str = "terminal.view.v1";
pub const METHOD_TERMINAL_VIEW: &str = "terminal.view";

pub const METHOD_SESSION_CREATE: &str = "session.create";
pub const METHOD_SESSION_LIST: &str = "session.list";
pub const METHOD_SESSION_ATTACH: &str = "session.attach";
pub const METHOD_SESSION_DETACH: &str = "session.detach";
pub const METHOD_SESSION_CLOSE: &str = "session.close";
pub const METHOD_SESSION_INPUT: &str = "session.input";
pub const METHOD_SESSION_RESIZE: &str = "session.resize";
pub const METHOD_SESSION_ACK: &str = "session.ack";
pub const METHOD_SESSION_SET_PALETTE: &str = "session.set_palette";
pub const METHOD_TERMINAL_SNAPSHOT: &str = "terminal.snapshot";

/// Topic of terminal frame deltas pushed to attached clients.
pub const TOPIC_TERMINAL_DELTA: &str = "terminal.delta";
/// Topic of terminal frame snapshots pushed when delta continuity breaks.
pub const TOPIC_TERMINAL_SNAPSHOT: &str = "terminal.snapshot";
/// Topic of session lifecycle and side-channel events.
pub const TOPIC_SESSION_EVENT: &str = "session.event";

/// Negociate the capabilities enabled for one connection.
///
/// An empty `client` list means the client places no restriction and receives
/// every capability the server declares, preserving server order (this keeps
/// the default empty-capability handshake working). A non-empty list yields
/// the intersection in server order. Duplicates are removed and client
/// capabilities the server does not declare are ignored.
pub fn negotiate_capabilities(server: &[String], client: &[String]) -> Vec<String> {
    use std::collections::HashSet;

    if client.is_empty() {
        let mut seen = HashSet::new();
        return server
            .iter()
            .filter(|capability| seen.insert(capability.as_str()))
            .cloned()
            .collect();
    }
    let requested: HashSet<&str> = client.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    server
        .iter()
        .filter(|capability| {
            requested.contains(capability.as_str()) && seen.insert(capability.as_str())
        })
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Session lifecycle DTOs
// ---------------------------------------------------------------------------

/// Public identity and state of one authoritative session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub session_id: String,
    pub label: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_pid: Option<u32>,
    pub cols: u16,
    pub rows: u16,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Unix seconds when the session was created.
    #[serde(default)]
    pub created_at: u64,
    /// Whether at least one client connection is currently attached.
    #[serde(default)]
    pub attached: bool,
    /// Unix seconds of the last attach, detach, input, resize or ack.
    #[serde(default)]
    pub last_active_at: u64,
    /// Unix seconds when the last attached client detached; `None` while a
    /// client is attached. Used by the daemon idle-session reaper.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detached_since: Option<u64>,
}

/// Parameters of `session.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCreateParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub cols: u16,
    pub rows: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrollback: Option<usize>,
}

/// Optional local-only extension of session.create. No arbitrary environment
/// entries, no admin credential, no serialization into session snapshots.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalControl {
    pub endpoint: std::net::SocketAddr,
    pub token: String,
    pub pane_id: String,
    pub exe: String,
}

#[derive(Serialize, Deserialize)]
pub struct SessionLaunch {
    #[serde(flatten)]
    pub params: SessionCreateParams,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<LocalControl>,
}

/// Operations on the single authoritative terminal. Search and copy return
/// to the requesting connection only, never as a broadcast clipboard push.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalViewParams {
    pub session_id: String,
    pub action: TerminalViewAction,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalViewAction {
    Scroll {
        delta: i32,
    },
    ScrollTo {
        offset: usize,
    },
    Search {
        query: String,
        limit: usize,
    },
    CopyRange {
        start: (isize, usize),
        end: (isize, usize),
    },
    Focus {
        focused: bool,
    },
    CellSize {
        width: u16,
        height: u16,
    },
    LineTimestamps {
        enabled: bool,
    },
    FrameInterval {
        millis: u64,
    },
    HoldPty {
        held: bool,
    },
    HoldResize {
        held: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalMatch {
    pub line: i32,
    pub start_col: usize,
    pub end_line: i32,
    pub end_col: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalViewResult {
    Applied,
    Search {
        query: String,
        generation: u64,
        matches: Vec<TerminalMatch>,
    },
    Copy {
        text: Option<String>,
    },
}

/// Result of `session.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCreateResult {
    pub session: SessionInfo,
}

/// Result of `session.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionListResult {
    pub sessions: Vec<SessionInfo>,
}

/// Parameters of `session.attach`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAttachParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_acked_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
}

/// How an attach request was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionAttachMode {
    /// The client receives a fresh snapshot and later deltas start at `seq + 1`.
    Snapshot,
    /// The generation matched and the client receives retained deltas after
    /// its last acknowledged sequence; no snapshot is sent.
    Resume,
}

/// Result of `session.attach`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAttachResult {
    pub session: SessionInfo,
    pub mode: SessionAttachMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<TerminalFrame>,
    pub seq: u64,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deltas: Vec<TerminalDeltaEnvelope>,
}

/// One pushed or replayed terminal delta, tagged with its session and
/// sequence number so a client can order and acknowledge it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalDeltaEnvelope {
    pub session_id: String,
    pub generation: u64,
    pub seq: u64,
    pub delta: TerminalFrameDelta,
}

/// Parameters of `session.detach`. Detaching stops pushes for the connection
/// without closing the authoritative session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDetachParams {
    pub session_id: String,
}

/// Parameters of `session.close`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCloseParams {
    pub session_id: String,
}

/// Parameters of `session.resize`. This is the only request that changes the
/// authoritative session's dimensions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionResizeParams {
    pub session_id: String,
    pub cols: u16,
    pub rows: u16,
}

/// Parameters of `session.ack`: the highest delta sequence the client applied.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAckParams {
    pub session_id: String,
    pub seq: u64,
}

/// Parameters of `terminal.snapshot`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSnapshotParams {
    pub session_id: String,
}

/// Result of `terminal.snapshot`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSnapshotResult {
    pub snapshot: TerminalFrame,
    pub seq: u64,
    pub generation: u64,
}

/// One pushed terminal snapshot, tagged with its session and sequence number
/// so a connection attached to several sessions can route it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSnapshotEnvelope {
    pub session_id: String,
    pub generation: u64,
    pub seq: u64,
    pub snapshot: TerminalFrame,
}

// ---------------------------------------------------------------------------
// Input DTOs
// ---------------------------------------------------------------------------

/// One input write for `session.input`.
///
/// The `bytes` and `pointer` variants carry standard base64 in `data`; use
/// [`encode_input_bytes`] / [`decode_input_bytes`] or the constructors on this
/// enum. `text` and `paste` carry UTF-8 text directly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionInput {
    /// Raw terminal input bytes.
    Bytes { data: String },
    /// Encoded mouse/pointer protocol bytes.
    Pointer { data: String },
    /// Typed text routed through the text input encoder.
    Text { text: String },
    /// Pasted text routed through the paste encoder.
    Paste { text: String },
}

impl SessionInput {
    pub fn bytes(data: &[u8]) -> Self {
        Self::Bytes {
            data: encode_input_bytes(data),
        }
    }

    pub fn pointer(data: &[u8]) -> Self {
        Self::Pointer {
            data: encode_input_bytes(data),
        }
    }

    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    pub fn paste(text: impl Into<String>) -> Self {
        Self::Paste { text: text.into() }
    }

    /// Decoded bytes for `bytes`/`pointer` inputs, or `None` for `text`/`paste`.
    pub fn decode_bytes(&self) -> Result<Option<Vec<u8>>, ProtocolError> {
        match self {
            Self::Bytes { data } | Self::Pointer { data } => decode_input_bytes(data).map(Some),
            Self::Text { .. } | Self::Paste { .. } => Ok(None),
        }
    }
}

/// Encode raw input bytes as standard base64 for [`SessionInput`].
pub fn encode_input_bytes(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Decode a [`SessionInput`] base64 payload, mapping failures to
/// [`ErrorCode::InvalidParams`].
pub fn decode_input_bytes(data: &str) -> Result<Vec<u8>, ProtocolError> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|error| {
            ProtocolError::new(
                ErrorCode::InvalidParams,
                format!("invalid base64 session input: {error}"),
            )
        })
}

/// Parameters of `session.input`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInputParams {
    pub session_id: String,
    pub input: SessionInput,
}

// ---------------------------------------------------------------------------
// Palette DTOs
// ---------------------------------------------------------------------------

/// One 24-bit wire colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<Rgb> for TerminalRgb {
    fn from(colour: Rgb) -> Self {
        Self {
            r: colour.r,
            g: colour.g,
            b: colour.b,
        }
    }
}

impl From<TerminalRgb> for Rgb {
    fn from(colour: TerminalRgb) -> Self {
        Self::new(colour.r, colour.g, colour.b)
    }
}

/// The plain terminal palette, mirroring `cob_term_core::Palette`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalPalette {
    pub ansi: [TerminalRgb; 16],
    pub foreground: TerminalRgb,
    pub background: TerminalRgb,
    pub cursor: TerminalRgb,
    pub bright_foreground: TerminalRgb,
    pub dim_foreground: TerminalRgb,
    pub dim_background: TerminalRgb,
}

impl From<Palette> for TerminalPalette {
    fn from(palette: Palette) -> Self {
        Self {
            ansi: palette.ansi.map(TerminalRgb::from),
            foreground: palette.foreground.into(),
            background: palette.background.into(),
            cursor: palette.cursor.into(),
            bright_foreground: palette.bright_foreground.into(),
            dim_foreground: palette.dim_foreground.into(),
            dim_background: palette.dim_background.into(),
        }
    }
}

impl From<TerminalPalette> for Palette {
    fn from(palette: TerminalPalette) -> Self {
        Self {
            ansi: palette.ansi.map(Rgb::from),
            foreground: palette.foreground.into(),
            background: palette.background.into(),
            cursor: palette.cursor.into(),
            bright_foreground: palette.bright_foreground.into(),
            dim_foreground: palette.dim_foreground.into(),
            dim_background: palette.dim_background.into(),
        }
    }
}

/// Parameters of `session.set_palette`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSetPaletteParams {
    pub session_id: String,
    pub palette: TerminalPalette,
}

// ---------------------------------------------------------------------------
// Event DTOs
// ---------------------------------------------------------------------------

/// Envelope of a `session.event` push.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEventEnvelope {
    pub session_id: String,
    pub event: SessionEventDto,
}

/// Side-channel event of one session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEventDto {
    /// The child process exited.
    Exited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<i32>,
    },
    /// The session reported an error.
    Error { message: String },
    /// The terminal emitted OSC 52 clipboard data.
    Clipboard { text: String },
    /// The terminal emitted a bell.
    Bell,
    /// Only sent after a client opts into terminal.view.
    Activity {
        running_processes: usize,
        observed: bool,
    },
    /// Session metadata changed (title and/or working directory).
    Meta {
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
}

// ---------------------------------------------------------------------------
// Frame wire DTOs
// ---------------------------------------------------------------------------

/// Exact 64-bit timestamp carried over the wire: whole seconds relative to the
/// Unix epoch (negative before it) plus nanoseconds inside the second.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalTimestamp {
    pub secs: i64,
    pub nanos: u32,
}

impl TerminalTimestamp {
    pub fn from_system_time(time: SystemTime) -> Self {
        match time.duration_since(UNIX_EPOCH) {
            Ok(duration) => Self {
                secs: duration.as_secs().min(i64::MAX as u64) as i64,
                nanos: duration.subsec_nanos(),
            },
            Err(error) => {
                let duration = error.duration();
                let secs = duration.as_secs().min(i64::MAX as u64) as i64;
                if duration.subsec_nanos() == 0 {
                    Self {
                        secs: -secs,
                        nanos: 0,
                    }
                } else {
                    Self {
                        secs: secs.saturating_neg().saturating_sub(1),
                        nanos: 1_000_000_000 - duration.subsec_nanos(),
                    }
                }
            }
        }
    }

    pub fn to_system_time(self) -> SystemTime {
        let time = if self.secs >= 0 {
            UNIX_EPOCH.checked_add(Duration::new(self.secs as u64, self.nanos))
        } else {
            UNIX_EPOCH
                .checked_sub(Duration::from_secs(self.secs.unsigned_abs()))
                .and_then(|time| time.checked_add(Duration::new(0, self.nanos)))
        };
        time.unwrap_or(UNIX_EPOCH)
    }
}

/// Wire form of `cob_term_core::Cursor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalCursorShape {
    Block,
    Underline,
    Beam,
}

impl Default for TerminalCursorShape {
    fn default() -> Self {
        Self::Block
    }
}

impl From<CursorShape> for TerminalCursorShape {
    fn from(shape: CursorShape) -> Self {
        match shape {
            CursorShape::Block => Self::Block,
            CursorShape::Underline => Self::Underline,
            CursorShape::Beam => Self::Beam,
        }
    }
}

impl From<TerminalCursorShape> for CursorShape {
    fn from(shape: TerminalCursorShape) -> Self {
        match shape {
            TerminalCursorShape::Block => Self::Block,
            TerminalCursorShape::Underline => Self::Underline,
            TerminalCursorShape::Beam => Self::Beam,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalCursor {
    pub col: u16,
    pub row: u16,
    #[serde(default)]
    pub shape: TerminalCursorShape,
    #[serde(default)]
    pub blinking: bool,
    #[serde(default)]
    pub visible: bool,
}

impl Default for TerminalCursor {
    fn default() -> Self {
        Self::from(Cursor::default())
    }
}

impl From<Cursor> for TerminalCursor {
    fn from(cursor: Cursor) -> Self {
        Self {
            col: cursor.col,
            row: cursor.row,
            shape: cursor.shape.into(),
            blinking: cursor.blinking,
            visible: cursor.visible,
        }
    }
}

impl From<TerminalCursor> for Cursor {
    fn from(cursor: TerminalCursor) -> Self {
        Self {
            col: cursor.col,
            row: cursor.row,
            shape: cursor.shape.into(),
            blinking: cursor.blinking,
            visible: cursor.visible,
        }
    }
}

/// Wire form of `cob_term_core::MouseMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalMouseMode {
    Off,
    Click,
    Drag,
    Motion,
}

impl Default for TerminalMouseMode {
    fn default() -> Self {
        Self::Off
    }
}

impl From<MouseMode> for TerminalMouseMode {
    fn from(mode: MouseMode) -> Self {
        match mode {
            MouseMode::Off => Self::Off,
            MouseMode::Click => Self::Click,
            MouseMode::Drag => Self::Drag,
            MouseMode::Motion => Self::Motion,
        }
    }
}

impl From<TerminalMouseMode> for MouseMode {
    fn from(mode: TerminalMouseMode) -> Self {
        match mode {
            TerminalMouseMode::Off => Self::Off,
            TerminalMouseMode::Click => Self::Click,
            TerminalMouseMode::Drag => Self::Drag,
            TerminalMouseMode::Motion => Self::Motion,
        }
    }
}

/// Wire form of `cob_term_core::Modes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalModes {
    #[serde(default)]
    pub app_cursor: bool,
    #[serde(default)]
    pub bracketed_paste: bool,
    #[serde(default)]
    pub mouse_mode: TerminalMouseMode,
    #[serde(default)]
    pub sgr_mouse: bool,
    #[serde(default)]
    pub alternate_screen: bool,
    #[serde(default)]
    pub show_cursor: bool,
    #[serde(default)]
    pub focus_events: bool,
    #[serde(default)]
    pub kitty_keyboard: u8,
    #[serde(default)]
    pub win32_input: bool,
}

impl From<Modes> for TerminalModes {
    fn from(modes: Modes) -> Self {
        Self {
            app_cursor: modes.app_cursor,
            bracketed_paste: modes.bracketed_paste,
            mouse_mode: modes.mouse_mode.into(),
            sgr_mouse: modes.sgr_mouse,
            alternate_screen: modes.alternate_screen,
            show_cursor: modes.show_cursor,
            focus_events: modes.focus_events,
            kitty_keyboard: modes.kitty_keyboard,
            win32_input: modes.win32_input,
        }
    }
}

impl From<TerminalModes> for Modes {
    fn from(modes: TerminalModes) -> Self {
        Self {
            app_cursor: modes.app_cursor,
            bracketed_paste: modes.bracketed_paste,
            mouse_mode: modes.mouse_mode.into(),
            sgr_mouse: modes.sgr_mouse,
            alternate_screen: modes.alternate_screen,
            show_cursor: modes.show_cursor,
            focus_events: modes.focus_events,
            kitty_keyboard: modes.kitty_keyboard,
            win32_input: modes.win32_input,
        }
    }
}

/// Wire form of `cob_term_core::StyleData`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalStyle {
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub underline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underline_color: Option<TerminalRgb>,
    #[serde(default)]
    pub underline_color_cached: bool,
    #[serde(default)]
    pub strikeout: bool,
}

impl From<StyleData> for TerminalStyle {
    fn from(style: StyleData) -> Self {
        Self {
            bold: style.bold,
            italic: style.italic,
            underline: style.underline,
            underline_color: style.underline_color.map(TerminalRgb::from),
            underline_color_cached: style.underline_color_cached,
            strikeout: style.strikeout,
        }
    }
}

impl From<TerminalStyle> for StyleData {
    fn from(style: TerminalStyle) -> Self {
        Self {
            bold: style.bold,
            italic: style.italic,
            underline: style.underline,
            underline_color: style.underline_color.map(Rgb::from),
            underline_color_cached: style.underline_color_cached,
            strikeout: style.strikeout,
        }
    }
}

/// Wire form of `cob_term_core::CellData`, including palette cache markers and
/// wide-character flags.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalCell {
    pub ch: char,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub zero: String,
    pub fg: TerminalRgb,
    pub bg: TerminalRgb,
    #[serde(default)]
    pub fg_cached: bool,
    #[serde(default)]
    pub bg_cached: bool,
    #[serde(default)]
    pub bg_default: bool,
    #[serde(default)]
    pub style: TerminalStyle,
    #[serde(default)]
    pub wide: bool,
    #[serde(default)]
    pub spacer: bool,
}

impl From<CellData> for TerminalCell {
    fn from(cell: CellData) -> Self {
        Self {
            ch: cell.ch,
            zero: cell.zero.iter().collect(),
            fg: cell.fg.into(),
            bg: cell.bg.into(),
            fg_cached: cell.fg_cached,
            bg_cached: cell.bg_cached,
            bg_default: cell.bg_default,
            style: cell.style.into(),
            wide: cell.wide,
            spacer: cell.spacer,
        }
    }
}

impl From<TerminalCell> for CellData {
    fn from(cell: TerminalCell) -> Self {
        Self {
            ch: cell.ch,
            zero: cell.zero.chars().collect(),
            fg: cell.fg.into(),
            bg: cell.bg.into(),
            fg_cached: cell.fg_cached,
            bg_cached: cell.bg_cached,
            bg_default: cell.bg_default,
            style: cell.style.into(),
            wide: cell.wide,
            spacer: cell.spacer,
        }
    }
}

/// One OSC 8 hyperlink span entry covering the cell at `index`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalHyperlink {
    pub index: u32,
    pub uri: String,
}

/// Wire form of a complete `FrameData` snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalFrame {
    pub cols: u16,
    pub rows: u16,
    #[serde(default)]
    pub cells: Vec<TerminalCell>,
    #[serde(default)]
    pub wrapped_rows: Vec<bool>,
    #[serde(default)]
    pub cursor: TerminalCursor,
    #[serde(default)]
    pub display_offset: usize,
    #[serde(default)]
    pub history_size: usize,
    #[serde(default)]
    pub modes: TerminalModes,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hyperlinks: Vec<TerminalHyperlink>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub row_timestamps: Vec<Option<TerminalTimestamp>>,
}

impl From<FrameData> for TerminalFrame {
    fn from(data: FrameData) -> Self {
        Self {
            cols: data.cols,
            rows: data.rows,
            cells: data.cells.into_iter().map(TerminalCell::from).collect(),
            wrapped_rows: data.wrapped_rows,
            cursor: data.cursor.into(),
            display_offset: data.display_offset,
            history_size: data.history_size,
            modes: data.modes.into(),
            generation: data.generation,
            hyperlinks: data
                .hyperlinks
                .into_iter()
                .map(|(index, uri)| TerminalHyperlink {
                    index,
                    uri: uri.to_string(),
                })
                .collect(),
            row_timestamps: data
                .row_timestamps
                .into_iter()
                .map(|time| time.map(TerminalTimestamp::from_system_time))
                .collect(),
        }
    }
}

impl From<TerminalFrame> for FrameData {
    fn from(frame: TerminalFrame) -> Self {
        Self {
            cols: frame.cols,
            rows: frame.rows,
            cells: frame.cells.into_iter().map(CellData::from).collect(),
            wrapped_rows: frame.wrapped_rows,
            cursor: frame.cursor.into(),
            display_offset: frame.display_offset,
            history_size: frame.history_size,
            modes: frame.modes.into(),
            generation: frame.generation,
            hyperlinks: frame
                .hyperlinks
                .into_iter()
                .map(|link| (link.index, Arc::from(link.uri)))
                .collect(),
            row_timestamps: frame
                .row_timestamps
                .into_iter()
                .map(|time| time.map(TerminalTimestamp::to_system_time))
                .collect(),
        }
    }
}

impl From<&Frame> for TerminalFrame {
    fn from(frame: &Frame) -> Self {
        Self::from(FrameData::from_frame(frame))
    }
}

impl From<Frame> for TerminalFrame {
    fn from(frame: Frame) -> Self {
        Self::from(FrameData::from_frame(&frame))
    }
}

impl From<TerminalFrame> for Frame {
    fn from(frame: TerminalFrame) -> Self {
        FrameData::from(frame).into_frame()
    }
}

/// One changed cell inside a [`TerminalFrameDelta`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalCellUpdate {
    pub index: usize,
    pub cell: TerminalCell,
}

/// Wire form of `cob_term_core::FrameDelta`. Absent optional fields did not
/// change; `cells` lists only cells that differ.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalFrameDelta {
    pub from_generation: u64,
    pub to_generation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cells: Vec<TerminalCellUpdate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_rows: Option<Vec<bool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<TerminalCursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_offset: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_size: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<TerminalModes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hyperlinks: Option<Vec<TerminalHyperlink>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_timestamps: Option<Vec<Option<TerminalTimestamp>>>,
}

impl From<FrameDelta> for TerminalFrameDelta {
    fn from(delta: FrameDelta) -> Self {
        Self {
            from_generation: delta.from_generation,
            to_generation: delta.to_generation,
            cells: delta
                .cells
                .into_iter()
                .map(|update| TerminalCellUpdate {
                    index: update.index,
                    cell: update.cell.into(),
                })
                .collect(),
            wrapped_rows: delta.wrapped_rows,
            cursor: delta.cursor.map(Into::into),
            display_offset: delta.display_offset,
            history_size: delta.history_size,
            modes: delta.modes.map(Into::into),
            hyperlinks: delta.hyperlinks.map(|links| {
                links
                    .into_iter()
                    .map(|(index, uri)| TerminalHyperlink {
                        index,
                        uri: uri.to_string(),
                    })
                    .collect()
            }),
            row_timestamps: delta.row_timestamps.map(|times| {
                times
                    .into_iter()
                    .map(|time| time.map(TerminalTimestamp::from_system_time))
                    .collect()
            }),
        }
    }
}

impl From<&FrameDelta> for TerminalFrameDelta {
    fn from(delta: &FrameDelta) -> Self {
        Self::from(delta.clone())
    }
}

impl From<TerminalFrameDelta> for FrameDelta {
    fn from(delta: TerminalFrameDelta) -> Self {
        Self {
            from_generation: delta.from_generation,
            to_generation: delta.to_generation,
            cells: delta
                .cells
                .into_iter()
                .map(|update| cob_term_core::CellUpdate {
                    index: update.index,
                    cell: update.cell.into(),
                })
                .collect(),
            wrapped_rows: delta.wrapped_rows,
            cursor: delta.cursor.map(Into::into),
            display_offset: delta.display_offset,
            history_size: delta.history_size,
            modes: delta.modes.map(Into::into),
            hyperlinks: delta.hyperlinks.map(|links| {
                links
                    .into_iter()
                    .map(|link| (link.index, Arc::from(link.uri)))
                    .collect()
            }),
            row_timestamps: delta.row_timestamps.map(|times| {
                times
                    .into_iter()
                    .map(|time| time.map(TerminalTimestamp::to_system_time))
                    .collect()
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    use std::fmt::Debug;

    fn caps(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn json_round_trip<T>(value: &T) -> serde_json::Value
    where
        T: Serialize + DeserializeOwned + PartialEq + Debug,
    {
        let encoded = serde_json::to_value(value).expect("serialize");
        let decoded: T = serde_json::from_value(encoded.clone()).expect("deserialize");
        assert_eq!(&decoded, value);
        encoded
    }

    fn sample_session() -> SessionInfo {
        SessionInfo {
            session_id: "s-1".into(),
            label: "bash".into(),
            title: "bash".into(),
            cwd: Some("/home/user".into()),
            shell_pid: Some(4242),
            cols: 80,
            rows: 24,
            running: true,
            exit_code: None,
            created_at: 1_700_000_000,
            attached: true,
            last_active_at: 1_700_000_100,
            detached_since: None,
        }
    }

    fn sample_frame_data() -> FrameData {
        let cell = |ch: char| CellData {
            ch,
            ..CellData::default()
        };
        let mut special = cell('中');
        special.fg = Rgb::new(1, 2, 3);
        special.bg = Rgb::new(4, 5, 6);
        special.fg_cached = true;
        special.bg_cached = true;
        special.bg_default = false;
        special.wide = true;
        special.style = StyleData {
            bold: true,
            italic: true,
            underline: true,
            underline_color: Some(Rgb::new(7, 8, 9)),
            underline_color_cached: true,
            strikeout: true,
        };
        let mut spacer = cell(' ');
        spacer.spacer = true;
        let mut combining = cell('e');
        combining.zero = Box::from(['\u{0301}', '\u{200d}']);
        combining.bg_default = false;

        FrameData {
            cols: 3,
            rows: 2,
            cells: vec![special, spacer, combining, cell('a'), cell('b'), cell('c')],
            wrapped_rows: vec![true, false],
            cursor: Cursor {
                col: 1,
                row: 1,
                shape: CursorShape::Beam,
                blinking: true,
                visible: true,
            },
            display_offset: 3,
            history_size: 12,
            modes: Modes {
                app_cursor: true,
                bracketed_paste: true,
                mouse_mode: MouseMode::Drag,
                sgr_mouse: true,
                alternate_screen: false,
                show_cursor: false,
                focus_events: true,
                kitty_keyboard: 5,
                win32_input: true,
            },
            generation: 42,
            hyperlinks: vec![
                (0, Arc::from("https://example.com")),
                (2, Arc::from("https://example.org")),
            ],
            row_timestamps: vec![
                Some(SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_700)),
                Some(SystemTime::UNIX_EPOCH - Duration::new(5, 300)),
            ],
        }
    }

    #[test]
    fn protocol_constants_match_the_wire_names() {
        assert_eq!(CAPABILITY_SESSION, "session");
        assert_eq!(CAPABILITY_TERMINAL, "terminal");
        assert_eq!(METHOD_SESSION_CREATE, "session.create");
        assert_eq!(METHOD_SESSION_LIST, "session.list");
        assert_eq!(METHOD_SESSION_ATTACH, "session.attach");
        assert_eq!(METHOD_SESSION_DETACH, "session.detach");
        assert_eq!(METHOD_SESSION_CLOSE, "session.close");
        assert_eq!(METHOD_SESSION_INPUT, "session.input");
        assert_eq!(METHOD_SESSION_RESIZE, "session.resize");
        assert_eq!(METHOD_SESSION_ACK, "session.ack");
        assert_eq!(METHOD_SESSION_SET_PALETTE, "session.set_palette");
        assert_eq!(METHOD_TERMINAL_SNAPSHOT, "terminal.snapshot");
        assert_eq!(TOPIC_TERMINAL_DELTA, "terminal.delta");
        assert_eq!(TOPIC_TERMINAL_SNAPSHOT, "terminal.snapshot");
        assert_eq!(TOPIC_SESSION_EVENT, "session.event");
    }

    #[test]
    fn capabilities_negotiate_empty_intersection_duplicates_and_unknown() {
        let server = caps(&["health", "session", "terminal", "session", "git"]);
        // An empty client list (ClientIdentity::default) gets everything the
        // server declares, in server order, without duplicates.
        assert_eq!(
            negotiate_capabilities(&server, &[]),
            caps(&["health", "session", "terminal", "git"])
        );

        // Intersection preserves server order and ignores unknown/duplicate
        // client capabilities.
        assert_eq!(
            negotiate_capabilities(
                &server,
                &caps(&["terminal", "unknown", "health", "terminal", "session"])
            ),
            caps(&["health", "session", "terminal"])
        );

        // Disjoint capabilities negotiate to nothing.
        assert!(negotiate_capabilities(&caps(&["session"]), &caps(&["files"])).is_empty());
        assert!(negotiate_capabilities(&[], &[]).is_empty());
    }

    #[test]
    fn session_dtos_round_trip_and_apply_defaults() {
        let info = sample_session();
        let value = json_round_trip(&info);
        assert_eq!(value["exit_code"], serde_json::Value::Null);
        assert!(!value.as_object().unwrap().contains_key("exit_code"));

        let minimal: SessionInfo = serde_json::from_value(serde_json::json!({
            "session_id": "s-2",
            "label": "sh",
            "title": "sh",
            "cols": 80,
            "rows": 24,
            "running": false
        }))
        .unwrap();
        assert_eq!(minimal.cwd, None);
        assert_eq!(minimal.shell_pid, None);
        assert_eq!(minimal.exit_code, None);

        json_round_trip(&SessionCreateParams {
            cwd: Some("/srv".into()),
            label: Some("build".into()),
            cols: 120,
            rows: 40,
            scrollback: Some(10_000),
        });
        let create: SessionCreateParams =
            serde_json::from_value(serde_json::json!({"cols": 80, "rows": 24})).unwrap();
        assert_eq!(create.cwd, None);
        assert_eq!(create.label, None);
        assert_eq!(create.scrollback, None);

        json_round_trip(&SessionCreateResult {
            session: info.clone(),
        });
        json_round_trip(&SessionListResult {
            sessions: vec![info.clone()],
        });
        json_round_trip(&SessionAttachParams {
            session_id: "s-1".into(),
            last_acked_seq: Some(9),
            generation: Some(4),
        });
        let attach: SessionAttachParams =
            serde_json::from_value(serde_json::json!({"session_id": "s-1"})).unwrap();
        assert_eq!(attach.last_acked_seq, None);
        assert_eq!(attach.generation, None);
        assert_eq!(
            serde_json::to_value(SessionAttachMode::Snapshot).unwrap(),
            serde_json::json!("snapshot")
        );
        assert_eq!(
            serde_json::to_value(SessionAttachMode::Resume).unwrap(),
            serde_json::json!("resume")
        );

        json_round_trip(&SessionDetachParams {
            session_id: "s-1".into(),
        });
        json_round_trip(&SessionCloseParams {
            session_id: "s-1".into(),
        });
        json_round_trip(&SessionResizeParams {
            session_id: "s-1".into(),
            cols: 100,
            rows: 30,
        });
        json_round_trip(&SessionAckParams {
            session_id: "s-1".into(),
            seq: 17,
        });
        json_round_trip(&TerminalSnapshotParams {
            session_id: "s-1".into(),
        });
        json_round_trip(&crate::OperationResult::ok());

        let frame = TerminalFrame::from(sample_frame_data());
        let result = TerminalSnapshotResult {
            snapshot: frame.clone(),
            seq: 23,
            generation: 42,
        };
        json_round_trip(&result);
        json_round_trip(&TerminalSnapshotEnvelope {
            session_id: "s-1".into(),
            generation: 42,
            seq: 23,
            snapshot: frame.clone(),
        });

        let delta = TerminalFrameDelta {
            from_generation: 42,
            to_generation: 43,
            cells: vec![TerminalCellUpdate {
                index: 4,
                cell: TerminalCell::from(CellData::default()),
            }],
            wrapped_rows: Some(vec![false, true]),
            cursor: Some(TerminalCursor::default()),
            display_offset: Some(1),
            history_size: Some(13),
            modes: Some(TerminalModes::default()),
            hyperlinks: Some(vec![TerminalHyperlink {
                index: 0,
                uri: "https://example.com".into(),
            }]),
            row_timestamps: Some(vec![None, Some(TerminalTimestamp { secs: 1, nanos: 2 })]),
        };
        let envelope = TerminalDeltaEnvelope {
            session_id: "s-1".into(),
            generation: 43,
            seq: 24,
            delta: delta.clone(),
        };
        json_round_trip(&envelope);
        json_round_trip(&SessionAttachResult {
            session: info.clone(),
            mode: SessionAttachMode::Snapshot,
            snapshot: Some(frame),
            seq: 23,
            generation: 42,
            deltas: Vec::new(),
        });
        json_round_trip(&SessionAttachResult {
            session: info,
            mode: SessionAttachMode::Resume,
            snapshot: None,
            seq: 24,
            generation: 43,
            deltas: vec![envelope],
        });
    }

    #[test]
    fn input_dtos_are_tagged_and_base64_helpers_validate() {
        assert_eq!(
            serde_json::to_value(SessionInput::bytes(b"hi")).unwrap(),
            serde_json::json!({"kind": "bytes", "data": "aGk="})
        );
        assert_eq!(
            serde_json::to_value(SessionInput::pointer(b"\x1b[M")).unwrap(),
            serde_json::json!({"kind": "pointer", "data": "G1tN"})
        );
        assert_eq!(
            serde_json::to_value(SessionInput::text("你好")).unwrap(),
            serde_json::json!({"kind": "text", "text": "你好"})
        );
        assert_eq!(
            serde_json::to_value(SessionInput::paste("a\nb")).unwrap(),
            serde_json::json!({"kind": "paste", "text": "a\nb"})
        );

        for input in [
            SessionInput::bytes(b"\x00raw\xff"),
            SessionInput::pointer(b"\x1b[<0;1;1M"),
            SessionInput::text("echo hi"),
            SessionInput::paste("pasted\ntext"),
        ] {
            json_round_trip(&SessionInputParams {
                session_id: "s-1".into(),
                input: input.clone(),
            });
        }

        let bytes = b"\x00hello\xff";
        assert_eq!(
            decode_input_bytes(&encode_input_bytes(bytes)).unwrap(),
            bytes
        );
        assert_eq!(
            SessionInput::bytes(bytes).decode_bytes().unwrap(),
            Some(bytes.to_vec())
        );
        assert_eq!(
            SessionInput::pointer(bytes).decode_bytes().unwrap(),
            Some(bytes.to_vec())
        );
        assert_eq!(SessionInput::text("x").decode_bytes().unwrap(), None);
        assert_eq!(SessionInput::paste("x").decode_bytes().unwrap(), None);

        let error = decode_input_bytes("not base64!").unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParams);
        let error = SessionInput::Bytes { data: "***".into() }
            .decode_bytes()
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParams);
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn palette_dtos_round_trip_losslessly() {
        let mut palette = Palette::default();
        palette.ansi[0] = Rgb::new(1, 2, 3);
        palette.ansi[15] = Rgb::new(250, 251, 252);
        palette.foreground = Rgb::new(10, 20, 30);
        palette.background = Rgb::new(40, 50, 60);
        palette.cursor = Rgb::new(70, 80, 90);
        palette.bright_foreground = Rgb::new(100, 110, 120);
        palette.dim_foreground = Rgb::new(130, 140, 150);
        palette.dim_background = Rgb::new(160, 170, 180);

        let wire = TerminalPalette::from(palette);
        let value = json_round_trip(&wire);
        assert_eq!(value["ansi"].as_array().unwrap().len(), 16);
        assert_eq!(
            value["ansi"][0],
            serde_json::json!({"r": 1, "g": 2, "b": 3})
        );
        let round_tripped: Palette = serde_json::from_value::<TerminalPalette>(value.clone())
            .unwrap()
            .into();
        assert_eq!(round_tripped, palette);

        json_round_trip(&SessionSetPaletteParams {
            session_id: "s-1".into(),
            palette: wire,
        });
        let rgb: Rgb = TerminalRgb { r: 9, g: 8, b: 7 }.into();
        assert_eq!(rgb, Rgb::new(9, 8, 7));
        assert_eq!(TerminalRgb::from(rgb), TerminalRgb { r: 9, g: 8, b: 7 });
    }

    #[test]
    fn session_events_round_trip_with_snake_case_tags() {
        let events = vec![
            SessionEventDto::Exited { code: Some(7) },
            SessionEventDto::Exited { code: None },
            SessionEventDto::Error {
                message: "boom".into(),
            },
            SessionEventDto::Clipboard {
                text: "copied".into(),
            },
            SessionEventDto::Bell,
            SessionEventDto::Meta {
                title: "bash".into(),
                cwd: Some("/tmp".into()),
            },
            SessionEventDto::Meta {
                title: "bash".into(),
                cwd: None,
            },
        ];
        for event in events {
            let envelope = SessionEventEnvelope {
                session_id: "s-1".into(),
                event,
            };
            let value = json_round_trip(&envelope);
            let event_value = &value["event"];
            match event_value["type"].as_str().unwrap() {
                "exited" => {
                    if envelope.event == (SessionEventDto::Exited { code: None }) {
                        assert!(!event_value.as_object().unwrap().contains_key("code"));
                    }
                }
                "error" => assert_eq!(event_value["message"], "boom"),
                "clipboard" => assert_eq!(event_value["text"], "copied"),
                "bell" => {}
                "meta" => {}
                other => panic!("unexpected event tag {other}"),
            }
        }
        assert_eq!(
            serde_json::to_value(SessionEventDto::Bell).unwrap(),
            serde_json::json!({"type": "bell"})
        );
        assert_eq!(
            serde_json::to_value(SessionEventDto::Exited { code: Some(1) }).unwrap(),
            serde_json::json!({"type": "exited", "code": 1})
        );
    }

    #[test]
    fn frame_wire_round_trips_every_field_and_timestamp_precision() {
        let data = sample_frame_data();
        let frame = data.clone().into_frame();
        let wire = TerminalFrame::from(&frame);
        let value = json_round_trip(&wire);

        let cursor = &value["cursor"];
        assert_eq!(cursor["shape"], "beam");
        assert_eq!(cursor["blinking"], true);
        let modes = &value["modes"];
        assert_eq!(modes["mouse_mode"], "drag");
        assert_eq!(modes["kitty_keyboard"], 5);
        assert_eq!(value["cells"][0]["ch"], "中");
        assert!(value["cells"][0].get("zero").is_none());
        assert_eq!(value["cells"][0]["fg_cached"], true);
        assert_eq!(value["cells"][0]["style"]["underline_color_cached"], true);
        assert_eq!(value["cells"][2]["zero"], "\u{0301}\u{200d}");
        let timestamp = &value["row_timestamps"][0];
        assert_eq!(timestamp["secs"], 1_700_000_000);
        assert_eq!(timestamp["nanos"], 123_456_700);
        let pre_epoch = &value["row_timestamps"][1];
        assert_eq!(pre_epoch["secs"], -6);
        assert_eq!(pre_epoch["nanos"], 999_999_700);

        // Wire encoding keeps nanosecond precision verbatim.
        let exact = TerminalTimestamp {
            secs: 1_700_000_000,
            nanos: 123_456_789,
        };
        let exact_json = serde_json::to_string(&exact).unwrap();
        assert!(exact_json.contains("\"nanos\":123456789"));
        assert_eq!(
            serde_json::from_str::<TerminalTimestamp>(&exact_json).unwrap(),
            exact
        );

        let decoded: TerminalFrame = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, wire);
        let restored: Frame = decoded.into();
        assert!(frame.shows_same_picture(&restored));
        assert_eq!(restored.generation, frame.generation);
        assert_eq!(FrameData::from_frame(&restored), data);
    }

    #[test]
    fn frame_delta_wire_round_trips_and_applies_to_the_target() {
        let before_data = sample_frame_data();
        let before = before_data.clone().into_frame();
        let mut after_data = before_data.clone();
        after_data.generation = 43;
        let mut changed = after_data.cells[4].clone();
        changed.ch = 'Z';
        changed.fg_cached = true;
        changed.style.bold = true;
        after_data.cells[4] = changed;
        after_data.wrapped_rows[1] = true;
        after_data.cursor.col = 2;
        after_data.cursor.shape = CursorShape::Underline;
        after_data.modes.show_cursor = true;
        after_data.hyperlinks = vec![(1, Arc::from("https://example.net"))];
        after_data.row_timestamps[1] = Some(SystemTime::UNIX_EPOCH + Duration::new(5, 500));
        let after = after_data.clone().into_frame();

        let delta = FrameDelta::diff(&before, &after).expect("same dimensions");
        let wire = TerminalFrameDelta::from(&delta);
        assert_eq!(TerminalFrameDelta::from(&delta), wire);
        let value = json_round_trip(&wire);
        // Only changed cells are present, and the delta carries the metadata
        // fields that changed.
        assert_eq!(value["cells"].as_array().unwrap().len(), 1);
        assert_eq!(value["cells"][0]["index"], 4);
        assert_eq!(value["display_offset"], serde_json::Value::Null);
        assert!(!value.as_object().unwrap().contains_key("display_offset"));
        assert!(value.get("cursor").is_some());
        assert!(value.get("modes").is_some());
        assert!(value.get("wrapped_rows").is_some());
        assert!(value.get("hyperlinks").is_some());
        assert!(value.get("row_timestamps").is_some());

        let decoded: TerminalFrameDelta = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, wire);
        let back = FrameDelta::from(decoded);
        assert_eq!(back, delta);
        let mut applied = before.clone();
        back.apply(&mut applied).unwrap();
        assert!(applied.shows_same_picture(&after));
        assert_eq!(applied.generation, after.generation);
        assert_eq!(FrameData::from_frame(&applied), after_data);

        // A cell-only delta omits all unchanged metadata fields on the wire.
        let mut cell_only_data = before_data.clone();
        cell_only_data.generation = 43;
        cell_only_data.cells[4].ch = 'Q';
        let cell_only_after = cell_only_data.into_frame();
        let cell_only = FrameDelta::diff(&before, &cell_only_after).unwrap();
        let wire = TerminalFrameDelta::from(cell_only);
        let text = serde_json::to_string(&wire).unwrap();
        assert!(!text.contains("wrapped_rows"));
        assert!(!text.contains("cursor"));
        assert!(!text.contains("modes"));
        assert!(!text.contains("hyperlinks"));
        assert!(!text.contains("row_timestamps"));
    }

    #[test]
    fn timestamp_round_trips_epoch_and_nanosecond_edges() {
        let times = [
            SystemTime::UNIX_EPOCH,
            SystemTime::UNIX_EPOCH + Duration::new(0, 1),
            SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 999_999_999),
            SystemTime::UNIX_EPOCH - Duration::new(0, 1),
            SystemTime::UNIX_EPOCH - Duration::new(1, 0),
            SystemTime::UNIX_EPOCH - Duration::new(1_700_000_000, 123_456_789),
        ];
        for time in times {
            let stamp = TerminalTimestamp::from_system_time(time);
            assert_eq!(stamp.to_system_time(), time, "timestamp {stamp:?}");
            json_round_trip(&stamp);
        }
    }
}
