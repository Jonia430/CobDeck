//! Bulk input-record injection for ConPTY programs that use Win32 input mode.
//!
//! A Win32-input program (Codex's Windows TUI is one) reads `INPUT_RECORD`s
//! rather than a terminal byte stream. Writing a large paste to the ConPTY
//! input pipe makes ConPTY translate every byte into a separate key record, so
//! the TUI consumes and redraws one character at a time. The console input
//! buffer is shared by the shell and its foreground TUI. Attaching to that
//! console lets us enqueue the whole paste through a few bounded
//! `WriteConsoleInputW` calls, after which the TUI can drain it as one burst.
//!
//! This is deliberately limited to large pastes in Win32 input mode. Regular
//! shell input keeps the ordered PTY path, and bracketed paste keeps its VT
//! protocol unchanged.

use std::fs::OpenOptions;
use std::io;
use std::os::windows::io::AsRawHandle;

use parking_lot::Mutex;
use windows_sys::Win32::System::Console::{
    AttachConsole, FreeConsole, INPUT_RECORD, INPUT_RECORD_0, KEY_EVENT, KEY_EVENT_RECORD,
    KEY_EVENT_RECORD_0, WriteConsoleInputW,
};

/// Below this size, the normal single PTY write is cheaper than attaching to
/// the console and allocating input records.
pub(crate) const MIN_DIRECT_PASTE_BYTES: usize = 1024;

/// Bound pathological clipboard payloads. Normal large pastes are streamed in
/// fixed-size input-record batches below, so this is not an allocation bound.
const MAX_DIRECT_PASTE_BYTES: usize = 8 * 1024 * 1024;
const RECORDS_PER_WRITE: usize = 64 * 1024;

/// `AttachConsole` changes console ownership for the whole process, so every
/// local actor must take turns even though they run on separate threads.
static CONSOLE_ATTACH: Mutex<()> = Mutex::new(());

struct ConsoleAttachment;

impl Drop for ConsoleAttachment {
    fn drop(&mut self) {
        // The GUI process has no console of its own. Detaching immediately
        // keeps this temporary attachment from affecting other threads.
        unsafe {
            FreeConsole();
        }
    }
}

/// Enqueue a large paste as key records in the shared console input buffer.
///
/// `Ok(false)` means the console was not available and nothing was written;
/// the caller may safely use its normal PTY path. Once any record has been
/// written, the function returns `Ok(true)` so a fallback cannot duplicate a
/// partial paste.
pub(crate) fn try_paste(pid: u32, text: &str) -> io::Result<bool> {
    if !(MIN_DIRECT_PASTE_BYTES..=MAX_DIRECT_PASTE_BYTES).contains(&text.len()) {
        return Ok(false);
    }

    let _attach = CONSOLE_ATTACH.lock();
    if unsafe { AttachConsole(pid) } == 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            // Another console is already attached, the shell exited, or the
            // console cannot be shared with this process.
            Some(5 | 6 | 31 | 87) => Ok(false),
            _ => Err(error),
        };
    }
    let _detach = ConsoleAttachment;

    let console = match OpenOptions::new().read(true).write(true).open("CONIN$") {
        Ok(console) => console,
        Err(error) if matches!(error.raw_os_error(), Some(2 | 5 | 6)) => return Ok(false),
        Err(error) => return Err(error),
    };
    let handle = console.as_raw_handle() as _;
    let mut records = Vec::with_capacity(RECORDS_PER_WRITE);
    let mut previous_was_cr = false;
    let mut wrote_any = false;
    for ch in text.chars() {
        push_key_record(&mut records, &mut previous_was_cr, ch);
        if records.len() >= RECORDS_PER_WRITE {
            match flush_records(handle, &mut records)? {
                Flush::Empty => {}
                Flush::Complete => wrote_any = true,
                Flush::Partial => {
                    // Do not emit the same text through the PTY after part of
                    // it has already reached the console input queue.
                    wrote_any = true;
                    return Ok(wrote_any);
                }
            }
        }
    }
    match flush_records(handle, &mut records)? {
        Flush::Empty => {}
        Flush::Complete => wrote_any = true,
        Flush::Partial => {
            wrote_any = true;
        }
    }
    Ok(wrote_any)
}

enum Flush {
    Empty,
    Complete,
    Partial,
}

/// One key-down record per character is the console equivalent of paste:
/// programs insert text from the key's `UnicodeChar`, while modifier state is
/// carried explicitly by each record and does not leak into later input.
#[cfg(test)]
fn key_records(text: &str) -> Vec<INPUT_RECORD> {
    let mut records = Vec::with_capacity(text.chars().count());
    let mut previous_was_cr = false;
    for ch in text.chars() {
        push_key_record(&mut records, &mut previous_was_cr, ch);
    }
    records
}

/// Append the records for one character. Clipboard text commonly uses CRLF. A
/// lone LF still means Enter, but CRLF submits once.
fn push_key_record(records: &mut Vec<INPUT_RECORD>, previous_was_cr: &mut bool, ch: char) {
    if ch == '\x1b' || ch == '\0' {
        *previous_was_cr = false;
        return;
    }
    let ch = if ch == '\n' {
        if *previous_was_cr {
            *previous_was_cr = false;
            return;
        }
        '\r'
    } else {
        *previous_was_cr = ch == '\r';
        ch
    };
    let mut units = [0u16; 2];
    for unit in ch.encode_utf16(&mut units) {
        let (virtual_key, scan_code) = match ch {
            '\r' => (0x0d, 0x1c),
            '\t' => (0x09, 0x0f),
            '\x08' => (0x08, 0x0e),
            _ => (0, 0),
        };
        records.push(INPUT_RECORD {
            EventType: KEY_EVENT as u16,
            Event: INPUT_RECORD_0 {
                KeyEvent: KEY_EVENT_RECORD {
                    bKeyDown: 1,
                    wRepeatCount: 1,
                    wVirtualKeyCode: virtual_key,
                    wVirtualScanCode: scan_code,
                    uChar: KEY_EVENT_RECORD_0 { UnicodeChar: *unit },
                    dwControlKeyState: 0,
                },
            },
        });
    }
}

/// Flush one bounded batch. A partial write is still success for the caller:
/// replaying the paste through the PTY would duplicate its prefix.
fn flush_records(
    handle: windows_sys::Win32::Foundation::HANDLE,
    records: &mut Vec<INPUT_RECORD>,
) -> io::Result<Flush> {
    if records.is_empty() {
        return Ok(Flush::Empty);
    }
    let mut written = 0u32;
    let ok =
        unsafe { WriteConsoleInputW(handle, records.as_ptr(), records.len() as u32, &mut written) };
    let total = records.len();
    records.clear();
    if written > 0 {
        if ok == 0 {
            log::warn!(
                "console paste wrote {written}/{total} records before failing: {}",
                io::Error::last_os_error()
            );
            return Ok(Flush::Partial);
        }
        return Ok(Flush::Complete);
    }
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Flush::Complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(record: &INPUT_RECORD) -> KEY_EVENT_RECORD {
        unsafe { record.Event.KeyEvent }
    }

    #[test]
    fn large_ascii_paste_is_one_key_record_per_character() {
        let records = key_records("ab");
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].EventType, KEY_EVENT as u16);
        assert_eq!(key(&records[0]).bKeyDown, 1);
        assert_eq!(unsafe { key(&records[0]).uChar.UnicodeChar }, b'a' as u16);
        assert_eq!(unsafe { key(&records[1]).uChar.UnicodeChar }, b'b' as u16);
    }

    #[test]
    fn crlf_submits_once_and_escape_is_dropped() {
        let records = key_records("a\r\n\x1bb\rc");
        let chars: Vec<u16> = records
            .iter()
            .map(|record| unsafe { key(record).uChar.UnicodeChar })
            .collect();
        assert_eq!(
            chars,
            vec![
                b'a' as u16,
                b'\r' as u16,
                b'b' as u16,
                b'\r' as u16,
                b'c' as u16
            ]
        );
    }

    #[test]
    fn supplementary_characters_use_their_utf16_units() {
        let records = key_records("😀");
        assert_eq!(records.len(), 2);
        assert_eq!(unsafe { key(&records[0]).uChar.UnicodeChar }, 0xd83d);
        assert_eq!(unsafe { key(&records[1]).uChar.UnicodeChar }, 0xde00);
    }
}
