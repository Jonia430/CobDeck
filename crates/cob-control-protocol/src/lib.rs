//! NDJSON protocol for the CobDeck local agent control plane.
//!
//! This crate is a pure protocol contract: message types, command DTOs,
//! structured errors, and line-delimited JSON framing. It has no GPUI, Tokio,
//! session, or desktop dependency so the desktop control endpoint, the
//! `cobdeck ctl` CLI, and future frontends (MCP server, tmux shim) can share
//! one wire definition.
//!
//! # Wire framing
//!
//! Messages are newline-delimited JSON (NDJSON): one compact UTF-8 JSON object
//! per line, terminated by `\n`. [`encode_line`] writes a single line and
//! escapes any line breaks inside strings through `serde_json`; [`read_message`]
//! decodes lines from any [`std::io::BufRead`]. The framing is synchronous and
//! runtime-agnostic; callers decide whether to run it on a Tokio task or a
//! blocking thread.
//!
//! Blank lines (empty or ASCII-whitespace-only) are skipped while reading so
//! keep-alive padding or stray newlines cannot break a stream. [`decode_line`]
//! reports a blank slice as [`CodecError::EmptyLine`] instead of skipping it,
//! because a single-line decoder has no next line to return. A final line
//! without a trailing newline is accepted at EOF. Lines longer than
//! [`MAX_LINE_LEN`] bytes (excluding the line terminator) are rejected and the
//! remainder of that line is drained so the stream can continue.
//!
//! # Message model
//!
//! Every frame is an [`Envelope`], tagged by its `type` field:
//!
//! - [`Envelope::Request`]: caller [`Request`] with a request `id` and one
//!   [`ControlCommand`];
//! - [`Envelope::Response`]: [`Response`] carrying either a typed
//!   [`ControlResult`] or a structured [`ControlError`];
//! - [`Envelope::Event`]: unsolicited [`Event`] with a sequence number, topic,
//!   and JSON payload.
//!
//! # Authorization and unsupported operations
//!
//! The protocol carries the command shape only; the desktop endpoint enforces
//! permissions around the authenticated caller pane. Commands default to the
//! caller's own pane unless an explicit `pane_id`/`tab_id` is supplied.
//! `split`/`new-tab` are allowed within the caller's workspace, `list` is
//! scoped to that workspace, and the caller may only control its own pane plus
//! panes or tabs it created. `focus` changes the in-app active tab/pane and
//! never steals OS window focus.
//!
//! Operations deliberately outside the first control-plane version must be
//! answered with [`ControlErrorCode::Unsupported`] (`unsupported`), including
//! workspace creation/deletion/rename/switch, moving tabs or panes across
//! workspaces or windows, host/connection management, settings, file or Git
//! writes, remote SSH/server panes, and OS window focus. Calling `wait` with
//! [`WaitCondition::AgentIdle`] on a plain shell is also reported as an error
//! that directs the caller to `exit` or `pattern`.

mod agent;
mod codec;
mod commands;
mod envelope;
mod error;

pub use agent::*;
pub use codec::*;
pub use commands::*;
pub use envelope::*;
pub use error::*;

/// Protocol version understood by this build.
pub const PROTOCOL_VERSION: u32 = 1;

#[cfg(test)]
mod tests;
