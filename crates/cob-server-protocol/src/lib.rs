//! Wire protocol between the CobDeck desktop client and `cobdeck-server`.
//!
//! The protocol is versioned independently from the product version. Version 1
//! uses newline-delimited JSON (one compact JSON object per line, UTF-8) over
//! the server's stdio transport. JSON keeps the skeleton inspectable with any
//! terminal; a later protocol version may switch framing or encoding without
//! changing the message model.
//!
//! Message classes:
//!
//! - control: [`ClientMessage::Hello`], [`ServerMessage::Welcome`],
//!   [`ClientMessage::Cancel`], [`ClientMessage::Ping`],
//!   [`ClientMessage::Pong`], [`ClientMessage::Goodbye`] and
//!   [`ServerMessage::Error`];
//! - RPC: [`ClientMessage::Request`] / [`ServerMessage::Response`];
//! - events: [`ServerMessage::Event`] (reserved for subscriptions).

use std::fmt;
use std::io::{self, BufRead, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Highest protocol version understood by this build.
pub const PROTOCOL_VERSION: u32 = 1;

/// Largest accepted JSON frame, excluding the trailing newline.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Default interval between server-initiated heartbeat pings.
pub const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 15_000;

/// Capability advertised by servers that answer the `health` RPC.
pub const CAPABILITY_HEALTH: &str = "health";
/// Capability advertised by servers that answer the `echo` RPC.
pub const CAPABILITY_ECHO: &str = "echo";

/// Target platform reported in the handshake.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformInfo {
    /// Operating system name, matching `std::env::consts::OS`.
    pub os: String,
    /// CPU architecture name, matching `std::env::consts::ARCH`.
    pub arch: String,
}

impl PlatformInfo {
    /// The platform this process is running on.
    pub fn current() -> Self {
        Self {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
        }
    }
}

/// Static description of a server build, printed by `--info` and used to
/// validate a remote binary before attaching to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub server_version: String,
    pub protocol_version: u32,
    pub platform: PlatformInfo,
    pub capabilities: Vec<String>,
}

/// Structured error carried by responses and control errors.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolError {
    pub code: ErrorCode,
    pub message: String,
    /// Whether retrying the same request later can succeed. Absent means no.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
}

impl ProtocolError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: None,
        }
    }

    pub fn retryable(mut self) -> Self {
        self.retryable = Some(true);
        self
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for ProtocolError {}

/// Machine-readable error codes. Serialized in `snake_case`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// A frame was not valid JSON or did not match a client message.
    MalformedFrame,
    /// A frame exceeded [`MAX_FRAME_BYTES`].
    FrameTooLarge,
    /// The client's protocol version is not supported by this server.
    UnsupportedProtocol,
    /// A non-handshake message arrived before `hello`.
    HandshakeRequired,
    /// More than one `hello` arrived on the same connection.
    AlreadyInitialized,
    /// The requested RPC method does not exist.
    UnknownMethod,
    /// The request parameters did not match the method's contract.
    InvalidParams,
    /// The request was cancelled by the client.
    Cancelled,
    /// Another server instance already owns the state directory.
    AlreadyRunning,
    /// The client did not answer heartbeat pings.
    HeartbeatTimeout,
    /// Unexpected server-side failure.
    Internal,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MalformedFrame => "malformed_frame",
            Self::FrameTooLarge => "frame_too_large",
            Self::UnsupportedProtocol => "unsupported_protocol",
            Self::HandshakeRequired => "handshake_required",
            Self::AlreadyInitialized => "already_initialized",
            Self::UnknownMethod => "unknown_method",
            Self::InvalidParams => "invalid_params",
            Self::Cancelled => "cancelled",
            Self::AlreadyRunning => "already_running",
            Self::HeartbeatTimeout => "heartbeat_timeout",
            Self::Internal => "internal",
        }
    }
}

/// Messages sent by the desktop client to the server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// First message on every connection; negotiates protocol and capabilities.
    Hello {
        protocol_version: u32,
        client_version: String,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    /// RPC request. `id` is chosen by the client and unique while in flight.
    Request {
        id: u64,
        method: String,
        #[serde(default)]
        params: Value,
    },
    /// Best-effort cancellation of an in-flight request.
    Cancel { id: u64 },
    /// Heartbeat probe; answered with `pong` carrying the same id.
    Ping { id: u64 },
    /// Reply to a server-initiated `ping`.
    Pong { id: u64 },
    /// Graceful close.
    Goodbye,
}

/// Messages sent by the server to the desktop client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// Response to a compatible `hello`.
    Welcome {
        protocol_version: u32,
        server_version: String,
        platform: PlatformInfo,
        capabilities: Vec<String>,
        heartbeat_interval_ms: u64,
    },
    /// RPC response. Exactly one of `result` and `error` is set.
    Response {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<ProtocolError>,
    },
    /// Event pushed by the server (reserved for subscriptions).
    Event {
        topic: String,
        seq: u64,
        #[serde(default)]
        payload: Value,
    },
    /// Connection-level protocol error without a request id.
    Error { error: ProtocolError },
    /// Heartbeat probe issued by the server.
    Ping { id: u64 },
    /// Reply to a client-initiated `ping`.
    Pong { id: u64 },
    /// Graceful acknowledgement of `goodbye`.
    Goodbye,
}

impl ServerMessage {
    pub fn response_ok(id: u64, result: Value) -> Self {
        Self::Response {
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn response_err(id: u64, error: ProtocolError) -> Self {
        Self::Response {
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// Result of the `health` RPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResult {
    pub status: String,
    pub server_version: String,
    pub protocol_version: u32,
    pub platform: PlatformInfo,
    pub uptime_ms: u64,
}

impl HealthResult {
    pub fn ok(server_version: impl Into<String>, platform: PlatformInfo, uptime_ms: u64) -> Self {
        Self {
            status: "ok".to_string(),
            server_version: server_version.into(),
            protocol_version: PROTOCOL_VERSION,
            platform,
            uptime_ms,
        }
    }
}

/// Parameters of the `echo` RPC.
pub fn echo_params(payload: Value) -> Value {
    serde_json::json!({ "payload": payload })
}

/// Payload returned by the `echo` RPC.
pub fn echo_payload(value: &Value) -> Result<Value, ProtocolError> {
    value
        .get("payload")
        .cloned()
        .ok_or_else(|| ProtocolError::new(ErrorCode::InvalidParams, "missing echo payload"))
}

/// Failure while reading or writing a protocol frame.
#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    TooLarge { limit: usize },
    Encode(serde_json::Error),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "frame I/O error: {error}"),
            Self::TooLarge { limit } => write!(f, "frame exceeds {limit} bytes"),
            Self::Encode(error) => write!(f, "frame encode error: {error}"),
        }
    }
}

impl std::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Encode(error) => Some(error),
            Self::TooLarge { .. } => None,
        }
    }
}

impl From<io::Error> for FrameError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Encode one message as a single JSON line without the trailing newline.
pub fn encode<T: Serialize>(message: &T) -> Result<Vec<u8>, FrameError> {
    serde_json::to_vec(message).map_err(FrameError::Encode)
}

/// Decode one JSON frame into a typed message.
pub fn decode<T: DeserializeOwned>(frame: &[u8]) -> Result<T, ProtocolError> {
    if frame.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::new(
            ErrorCode::FrameTooLarge,
            format!("frame exceeds {MAX_FRAME_BYTES} bytes"),
        ));
    }
    serde_json::from_slice(frame).map_err(|error| {
        ProtocolError::new(
            ErrorCode::MalformedFrame,
            format!("invalid message: {error}"),
        )
    })
}

/// Read one newline-terminated frame, bounded by [`MAX_FRAME_BYTES`].
///
/// Returns `Ok(None)` at a clean EOF before any byte of the next frame. A bare
/// `\r\n` terminator is accepted; the returned buffer excludes the terminator.
pub fn read_frame<R: BufRead>(reader: &mut R) -> Result<Option<Vec<u8>>, FrameError> {
    let mut frame = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if frame.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&byte| byte == b'\n') {
            if frame.len() + pos > MAX_FRAME_BYTES {
                // Consume the rest of the oversized line so callers can keep
                // reading subsequent frames.
                reader.consume(pos + 1);
                return Err(FrameError::TooLarge {
                    limit: MAX_FRAME_BYTES,
                });
            }
            frame.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            break;
        }
        let len = available.len();
        if frame.len() + len > MAX_FRAME_BYTES {
            reader.consume(len);
            return Err(FrameError::TooLarge {
                limit: MAX_FRAME_BYTES,
            });
        }
        frame.extend_from_slice(available);
        reader.consume(len);
    }
    if frame.last() == Some(&b'\r') {
        frame.pop();
    }
    Ok(Some(frame))
}

/// Write one message as a JSON line and flush it.
pub fn write_message<W: Write, T: Serialize>(
    writer: &mut W,
    message: &T,
) -> Result<(), FrameError> {
    let mut bytes = encode(message)?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge {
            limit: MAX_FRAME_BYTES,
        });
    }
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn client_message_round_trips_as_tagged_json() {
        let messages = vec![
            ClientMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                client_version: "0.2.4".into(),
                capabilities: vec!["health".into()],
            },
            ClientMessage::Request {
                id: 7,
                method: "health".into(),
                params: serde_json::json!({}),
            },
            ClientMessage::Cancel { id: 7 },
            ClientMessage::Ping { id: 9 },
            ClientMessage::Pong { id: 9 },
            ClientMessage::Goodbye,
        ];
        let mut wire = Vec::new();
        for message in &messages {
            write_message(&mut wire, message).unwrap();
        }
        let mut reader = Cursor::new(wire);
        for expected in &messages {
            let frame = read_frame(&mut reader).unwrap().unwrap();
            let decoded: ClientMessage = decode(&frame).unwrap();
            assert_eq!(&decoded, expected);
        }
        assert!(read_frame(&mut reader).unwrap().is_none());
    }

    #[test]
    fn server_messages_omit_absent_response_fields() {
        let ok = ServerMessage::response_ok(1, serde_json::json!({"status":"ok"}));
        let text = String::from_utf8(encode(&ok).unwrap()).unwrap();
        assert!(text.contains("\"type\":\"response\""));
        assert!(!text.contains("\"error\""));

        let err =
            ServerMessage::response_err(2, ProtocolError::new(ErrorCode::UnknownMethod, "nope"));
        let text = String::from_utf8(encode(&err).unwrap()).unwrap();
        assert!(text.contains("\"code\":\"unknown_method\""));
        assert!(!text.contains("\"result\""));
    }

    #[test]
    fn read_frame_accepts_crlf_and_bare_eof_tail() {
        let mut reader = Cursor::new(b"{\"type\":\"goodbye\"}\r\n{\"type\":\"goodbye\"}".to_vec());
        let first = read_frame(&mut reader).unwrap().unwrap();
        assert_eq!(
            decode::<ClientMessage>(&first).unwrap(),
            ClientMessage::Goodbye
        );
        // A trailing frame without newline is still surfaced at EOF.
        let second = read_frame(&mut reader).unwrap().unwrap();
        assert_eq!(
            decode::<ClientMessage>(&second).unwrap(),
            ClientMessage::Goodbye
        );
        assert!(read_frame(&mut reader).unwrap().is_none());
    }

    #[test]
    fn oversized_frame_is_rejected_without_unbounded_allocation() {
        let mut input = vec![b'x'; MAX_FRAME_BYTES + 1];
        input.push(b'\n');
        input.extend_from_slice(b"{}\n");
        let mut reader = Cursor::new(input);
        let error = read_frame(&mut reader).unwrap_err();
        assert!(matches!(error, FrameError::TooLarge { .. }));
        // The reader stays aligned on the next frame after the oversized line.
        let next = read_frame(&mut reader).unwrap().unwrap();
        assert_eq!(next, b"{}");
    }

    #[test]
    fn malformed_json_maps_to_malformed_frame() {
        let error = decode::<ClientMessage>(b"not-json").unwrap_err();
        assert_eq!(error.code, ErrorCode::MalformedFrame);
        assert!(!error.to_string().is_empty());
    }

    #[test]
    fn health_result_round_trips() {
        let health = HealthResult::ok(
            "0.2.4",
            PlatformInfo {
                os: "linux".into(),
                arch: "x86_64".into(),
            },
            123,
        );
        let value = serde_json::to_value(&health).unwrap();
        let decoded: HealthResult = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, health);
    }
}
