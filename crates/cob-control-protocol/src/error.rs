//! Stable error codes and structured error payloads for control responses.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Machine-readable error codes, serialized in `snake_case`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlErrorCode {
    /// The frame or command was malformed, unknown, or had invalid parameters.
    InvalidRequest,
    /// The target pane, tab, workspace, or session does not exist.
    NotFound,
    /// The caller is not allowed to control the target pane or tab.
    PermissionDenied,
    /// The operation is outside the supported control-plane surface.
    ///
    /// This includes workspace management, cross-workspace or cross-window
    /// moves, host/connection management, settings, file or Git writes,
    /// remote SSH/server panes, and OS window focus.
    Unsupported,
    /// A `wait` condition was not met before its timeout expired.
    Timeout,
    /// Unexpected failure while handling a valid request.
    Internal,
}

impl ControlErrorCode {
    /// Stable `snake_case` identifier used on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::NotFound => "not_found",
            Self::PermissionDenied => "permission_denied",
            Self::Unsupported => "unsupported",
            Self::Timeout => "timeout",
            Self::Internal => "internal",
        }
    }
}

impl fmt::Display for ControlErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured error carried by an error [`crate::Response`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlError {
    /// Stable error code for programmatic handling.
    pub code: ControlErrorCode,
    /// Human-readable explanation.
    pub message: String,
}

impl ControlError {
    /// Build an error from a code and message.
    pub fn new(code: ControlErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Build an `unsupported` error for an operation outside version 1.
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ControlErrorCode::Unsupported, message)
    }
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ControlError {}
