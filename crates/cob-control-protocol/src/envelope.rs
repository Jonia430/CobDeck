//! Request, response, event, and unified frame envelopes.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{ControlCommand, ControlError, ControlResult};

/// A request frame: a caller-chosen `id` paired with one control command.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Request identifier chosen by the client; responses echo it.
    pub id: u64,
    /// Command and parameters, flattened into the request object.
    #[serde(flatten)]
    pub command: ControlCommand,
}

impl Request {
    /// Build a request from an id and command.
    pub fn new(id: u64, command: ControlCommand) -> Self {
        Self { id, command }
    }
}

/// A response frame. Exactly one of `result` and `error` is populated.
///
/// The response helpers enforce that invariant. The `command` tag inside
/// `result` echoes the command that produced it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// Request id echoed from the corresponding [`Request`].
    pub id: u64,
    /// Successful command result; absent on errors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ControlResult>,
    /// Structured error; absent on success.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ControlError>,
}

impl Response {
    /// Build a successful response.
    pub fn ok(id: u64, result: ControlResult) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
        }
    }

    /// Build an error response.
    pub fn err(id: u64, error: ControlError) -> Self {
        Self {
            id,
            result: None,
            error: Some(error),
        }
    }

    /// Whether this response carries a result.
    pub fn is_ok(&self) -> bool {
        self.result.is_some() && self.error.is_none()
    }

    /// Whether this response carries an error.
    pub fn is_err(&self) -> bool {
        self.error.is_some() && self.result.is_none()
    }
}

/// An unsolicited event frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Monotonic event sequence number.
    pub seq: u64,
    /// Event topic name.
    pub topic: String,
    /// Event payload; defaults to `null` when omitted.
    #[serde(default)]
    pub payload: Value,
}

impl Event {
    /// Build an event with a JSON payload.
    pub fn new(seq: u64, topic: impl Into<String>, payload: Value) -> Self {
        Self {
            seq,
            topic: topic.into(),
            payload,
        }
    }
}

/// Any message that can appear on the control stream.
///
/// The envelope is tagged by `type` (`request`, `response`, or `event`) and
/// flattens the variant payload into the same JSON object.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Envelope {
    /// Client request.
    Request(Request),
    /// Server response.
    Response(Response),
    /// Unsolicited event.
    Event(Event),
}

impl From<Request> for Envelope {
    fn from(request: Request) -> Self {
        Self::Request(request)
    }
}

impl From<Response> for Envelope {
    fn from(response: Response) -> Self {
        Self::Response(response)
    }
}

impl From<Event> for Envelope {
    fn from(event: Event) -> Self {
        Self::Event(event)
    }
}
