//! Incremental OSC scanner for the working directory a shell reports itself.
//!
//! PowerShell keeps its location in the runspace, so `cd` never updates the
//! process cwd that [`crate::SessionHandle::current_dir`] reads. The injected
//! prompt writes Windows Terminal's cwd sequence, `OSC 9 ; 9 ; <path> ST`
//! (terminated with `BEL` here), and the actor scans it out of the byte
//! stream. cmd.exe and POSIX shells update the process cwd themselves, so
//! their panes never emit it and keep the fallback.
//!
//! The scanner is byte-based and honest about chunking: an escape sequence may
//! be split across PTY reads, and an unrelated OSC (title, hyperlink, clipboard)
//! must never be mistaken for the cwd one.

use std::path::{Path, PathBuf};

/// Longest OSC payload the scanner keeps. A shell path is far below this; a
/// longer sequence is dropped instead of growing memory without bound.
const MAX_PAYLOAD: usize = 4096;

/// The scanner's state across output chunks.
#[derive(Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    /// Saw `ESC` in the ground state; only `]` starts an OSC.
    Escape,
    /// Inside `ESC ] …`.
    Osc,
    /// Saw `ESC` inside an OSC; `\\` finishes it (ST), another `]` restarts it.
    OscEscape,
}

/// Incremental `OSC 9;9;<path>` scanner.
#[derive(Default)]
pub(crate) struct CwdOsc {
    state: State,
    payload: Vec<u8>,
    /// The payload outgrew [`MAX_PAYLOAD`]; ignore the rest of this sequence.
    overflowed: bool,
}

impl CwdOsc {
    /// Feed one output chunk. Returns the directory when this chunk completed
    /// a cwd sequence.
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Option<PathBuf> {
        let mut found = None;
        for &byte in bytes {
            let next = match self.state {
                State::Ground => {
                    if byte == 0x1b {
                        State::Escape
                    } else {
                        State::Ground
                    }
                }
                State::Escape => match byte {
                    b']' => {
                        self.begin_osc();
                        State::Osc
                    }
                    // A second ESC still begins the same sequence; anything
                    // else is a one-byte non-OSC escape sequence.
                    0x1b => State::Escape,
                    _ => State::Ground,
                },
                State::Osc => match byte {
                    0x07 => {
                        // A later sequence in the same chunk is newer.
                        if let Some(path) = self.finish() {
                            found = Some(path);
                        }
                        State::Ground
                    }
                    0x1b => State::OscEscape,
                    _ => {
                        if self.payload.len() < MAX_PAYLOAD {
                            self.payload.push(byte);
                        } else {
                            self.overflowed = true;
                        }
                        State::Osc
                    }
                },
                State::OscEscape => match byte {
                    // ST is `ESC \`; the payload was complete before the ESC.
                    b'\\' => {
                        if let Some(path) = self.finish() {
                            found = Some(path);
                        }
                        State::Ground
                    }
                    // Some programs start a new OSC without terminating the
                    // previous one; keep only the newer payload.
                    b']' => {
                        self.begin_osc();
                        State::Osc
                    }
                    // Any other escape aborts this OSC.
                    _ => {
                        self.begin_osc();
                        State::Ground
                    }
                },
            };
            self.state = next;
        }
        found
    }

    fn begin_osc(&mut self) {
        self.payload.clear();
        self.overflowed = false;
    }

    /// Interpret the buffered payload and reset it.
    fn finish(&mut self) -> Option<PathBuf> {
        let overflowed = std::mem::replace(&mut self.overflowed, false);
        let payload = std::mem::take(&mut self.payload);
        if overflowed {
            return None;
        }
        let text = std::str::from_utf8(&payload).ok()?;
        let path = text.strip_prefix("9;9;")?.trim();
        if path.is_empty() || !is_absolute_shell_path(path) {
            return None;
        }
        Some(PathBuf::from(path))
    }
}

/// Whether a reported directory is rooted. `Path::is_absolute` is per-platform,
/// while the shell that reports the path may speak a different convention
/// (tests run on Unix, the emitter is Windows), so both forms are accepted: a
/// drive path `C:\…` or a UNC path, and a POSIX `/…`.
fn is_absolute_shell_path(text: &str) -> bool {
    if Path::new(text).is_absolute() {
        return true;
    }
    let bytes = text.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        return true;
    }
    text.starts_with(r"\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cwd_sequence_is_detected_in_one_chunk() {
        let mut osc = CwdOsc::default();
        let bytes = b"\x1b]9;9;D:\\work\\apps\x07";
        assert_eq!(
            osc.feed(bytes),
            Some(PathBuf::from(r"D:\work\apps")),
            "BEL-terminated cwd sequence was not read"
        );
    }

    #[test]
    fn a_sequence_split_across_chunks_is_still_detected() {
        let mut osc = CwdOsc::default();
        assert_eq!(osc.feed(b"\x1b]9;9;D:\\wor"), None);
        assert_eq!(osc.feed(b"k\\apps"), None);
        assert_eq!(
            osc.feed(b"\x07"),
            Some(PathBuf::from(r"D:\work\apps")),
            "a cwd sequence split across PTY reads was lost"
        );
    }

    #[test]
    fn an_esc_backslash_string_terminator_also_ends_the_sequence() {
        let mut osc = CwdOsc::default();
        let path = osc.feed(b"\x1b]9;9;D:\\project\x1b\\");
        assert_eq!(path, Some(PathBuf::from(r"D:\project")));
    }

    #[test]
    fn other_osc_sequences_and_relative_paths_are_ignored() {
        let mut osc = CwdOsc::default();
        assert_eq!(osc.feed(b"\x1b]0;title\x07"), None, "a title is not a cwd");
        assert_eq!(
            osc.feed(b"\x1b]8;;https://example.com\x07"),
            None,
            "a hyperlink is not a cwd"
        );
        assert_eq!(
            osc.feed(b"\x1b]9;9;relative\\path\x07"),
            None,
            "a relative path is not trusted as a workspace root"
        );
        assert_eq!(
            osc.feed(b"\x1b]9;9;\x07"),
            None,
            "an empty path is not a workspace root"
        );
    }

    #[test]
    fn an_overlong_payload_is_dropped_without_growing() {
        let mut osc = CwdOsc::default();
        let mut bytes = b"\x1b]9;9;D:\\".to_vec();
        bytes.extend(std::iter::repeat_n(b'x', MAX_PAYLOAD + 32));
        bytes.push(0x07);
        assert_eq!(osc.feed(&bytes), None);
        // The scanner is back in the ground state and still works.
        assert_eq!(
            osc.feed(b"\x1b]9;9;D:\\ok\x07"),
            Some(PathBuf::from(r"D:\ok"))
        );
    }

    #[test]
    fn the_last_complete_sequence_in_a_chunk_wins() {
        let mut osc = CwdOsc::default();
        let bytes = b"\x1b]9;9;D:\\one\x07text\x1b]9;9;D:\\two\x07";
        assert_eq!(osc.feed(bytes), Some(PathBuf::from(r"D:\two")));
    }
}
