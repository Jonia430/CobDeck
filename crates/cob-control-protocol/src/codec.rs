//! Synchronous NDJSON line codec built on `std::io` and `serde_json`.
//!
//! The codec does not depend on a Tokio runtime or an async transport. It
//! encodes one compact JSON object per line, terminated by `\n`, and decodes
//! lines through [`std::io::BufRead`].
//!
//! # Blank line policy
//!
//! [`read_line`] and [`read_message`] skip lines that are empty or contain
//! only ASCII whitespace, and report a clean end of stream as `Ok(None)`.
//! [`decode_line`] works on a single slice, so a blank slice is reported as
//! [`CodecError::EmptyLine`] instead. A final non-blank line without a trailing
//! newline is accepted at EOF.
//!
//! # Size limit
//!
//! One line may carry at most [`MAX_LINE_LEN`] bytes of JSON, excluding the
//! line terminator (`\n` or `\r\n`). Encoding and decoding both reject longer
//! lines with [`CodecError::LineTooLong`]. While reading, the rest of an
//! oversized line is drained through its newline so later lines on the same
//! stream remain readable.

use std::fmt;
use std::io::{self, BufRead, Write};

use serde::Serialize;
use serde::de::DeserializeOwned;

/// Maximum bytes of JSON accepted on one NDJSON line, excluding the line
/// terminator.
pub const MAX_LINE_LEN: usize = 1024 * 1024;

/// Failure while encoding or decoding NDJSON control frames.
#[derive(Debug)]
pub enum CodecError {
    /// Underlying stream I/O failed.
    Io(io::Error),
    /// A JSON value ended before it was complete (for example a truncated
    /// line). A clean end of stream before the next line is not an error; it
    /// is reported as `Ok(None)` by [`read_line`] and [`read_message`].
    Eof(String),
    /// A line exceeded [`MAX_LINE_LEN`] bytes.
    LineTooLong { limit: usize },
    /// A single-line decode was given an empty or whitespace-only slice.
    EmptyLine,
    /// The line was not valid single-line JSON.
    InvalidJson(String),
    /// The JSON value did not match the expected message type.
    TypeMismatch(String),
    /// A value could not be serialized to a single JSON line.
    Encode(String),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "codec I/O error: {error}"),
            Self::Eof(message) => write!(f, "incomplete JSON line: {message}"),
            Self::LineTooLong { limit } => write!(f, "line exceeds {limit} bytes"),
            Self::EmptyLine => f.write_str("blank line is not a message"),
            Self::InvalidJson(message) => write!(f, "invalid JSON line: {message}"),
            Self::TypeMismatch(message) => write!(f, "unexpected message shape: {message}"),
            Self::Encode(message) => write!(f, "encode error: {message}"),
        }
    }
}

impl std::error::Error for CodecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for CodecError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn map_decode_error(error: serde_json::Error) -> CodecError {
    use serde_json::error::Category;

    let message = error.to_string();
    match error.classify() {
        Category::Io => CodecError::Io(io::Error::other(message)),
        Category::Syntax => CodecError::InvalidJson(message),
        Category::Data => CodecError::TypeMismatch(message),
        Category::Eof => CodecError::Eof(message),
    }
}

/// Encode one message as a single compact JSON line terminated by `\n`.
///
/// The returned buffer always contains exactly one trailing newline. Nested
/// newlines inside string values are escaped by `serde_json`.
pub fn encode_line<T: Serialize>(message: &T) -> Result<Vec<u8>, CodecError> {
    let mut bytes =
        serde_json::to_vec(message).map_err(|error| CodecError::Encode(error.to_string()))?;
    if bytes.len() > MAX_LINE_LEN {
        return Err(CodecError::LineTooLong {
            limit: MAX_LINE_LEN,
        });
    }
    if bytes.iter().any(|&byte| byte == b'\n' || byte == b'\r') {
        return Err(CodecError::Encode(
            "encoded message contains an unescaped line break".to_string(),
        ));
    }
    bytes.push(b'\n');
    Ok(bytes)
}

/// Decode one JSON line into a typed message.
///
/// A single trailing `\n` or `\r\n` terminator is accepted and ignored. Raw
/// line breaks anywhere else in the slice are rejected because a message must
/// occupy exactly one line. Blank slices return [`CodecError::EmptyLine`].
pub fn decode_line<T: DeserializeOwned>(line: &[u8]) -> Result<T, CodecError> {
    let payload = line.strip_suffix(b"\n").unwrap_or(line);
    let payload = payload.strip_suffix(b"\r").unwrap_or(payload);
    if payload.iter().any(|&byte| byte == b'\n' || byte == b'\r') {
        return Err(CodecError::InvalidJson(
            "message contains an embedded line break".to_string(),
        ));
    }
    if payload
        .iter()
        .all(|byte| matches!(byte, b' ' | b'\t' | b'\x0b' | b'\x0c'))
    {
        return Err(CodecError::EmptyLine);
    }
    if payload.len() > MAX_LINE_LEN {
        return Err(CodecError::LineTooLong {
            limit: MAX_LINE_LEN,
        });
    }
    serde_json::from_slice(payload).map_err(map_decode_error)
}

/// Read the next non-blank line from `reader`, without its terminator.
///
/// Returns `Ok(None)` at a clean EOF. Blank lines (empty or ASCII-whitespace
/// only) are skipped. A line longer than [`MAX_LINE_LEN`] bytes is drained up
/// to its newline and reported as [`CodecError::LineTooLong`]; the next call
/// continues at the following line. A final unterminated line is accepted.
pub fn read_line<R: BufRead>(reader: &mut R) -> Result<Option<Vec<u8>>, CodecError> {
    loop {
        let mut line = Vec::new();
        let mut read_any = false;
        let mut oversize = false;
        loop {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                if oversize {
                    return Err(CodecError::LineTooLong {
                        limit: MAX_LINE_LEN,
                    });
                }
                if !read_any {
                    return Ok(None);
                }
                break;
            }
            read_any = true;
            if let Some(pos) = available.iter().position(|&byte| byte == b'\n') {
                if oversize {
                    reader.consume(pos + 1);
                    return Err(CodecError::LineTooLong {
                        limit: MAX_LINE_LEN,
                    });
                }
                if line.len() + pos > MAX_LINE_LEN + 1 {
                    reader.consume(pos + 1);
                    return Err(CodecError::LineTooLong {
                        limit: MAX_LINE_LEN,
                    });
                }
                line.extend_from_slice(&available[..pos]);
                reader.consume(pos + 1);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.len() > MAX_LINE_LEN {
                    return Err(CodecError::LineTooLong {
                        limit: MAX_LINE_LEN,
                    });
                }
                break;
            }
            let len = available.len();
            if !oversize {
                // Allow one extra byte for a trailing `\r` whose `\n` may land
                // in the next buffer chunk.
                if line.len() + len > MAX_LINE_LEN + 1 {
                    oversize = true;
                    line.clear();
                } else {
                    line.extend_from_slice(available);
                }
            }
            reader.consume(len);
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if line.len() > MAX_LINE_LEN {
            return Err(CodecError::LineTooLong {
                limit: MAX_LINE_LEN,
            });
        }
        if line
            .iter()
            .all(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b'\x0b' | b'\x0c'))
        {
            continue;
        }
        return Ok(Some(line));
    }
}

/// Write one message as an NDJSON line and flush the writer.
pub fn write_line<W: Write, T: Serialize>(writer: &mut W, message: &T) -> Result<(), CodecError> {
    let bytes = encode_line(message)?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

/// Read and decode the next non-blank message from `reader`.
///
/// Returns `Ok(None)` at a clean EOF.
pub fn read_message<R: BufRead, T: DeserializeOwned>(
    reader: &mut R,
) -> Result<Option<T>, CodecError> {
    match read_line(reader)? {
        Some(line) => decode_line(&line).map(Some),
        None => Ok(None),
    }
}
