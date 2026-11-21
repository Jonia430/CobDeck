//! Key encoding through libghostty-vt's encoder, used only while a program
//! has the Kitty keyboard protocol enabled.
//!
//! `input::encode_key` keeps its byte-for-byte xterm path for every other
//! program: shells, ConPTY (DECSET 9001) and anything that never sent
//! `CSI > flags u` must not see `CSI u` sequences. Once the flags are
//! non-zero the protocol is what the program parses, so the kernel's encoder
//! decides how Ctrl+I, Shift+Enter, Escape and friends travel -- that is the
//! disambiguation the old encoder could not express.
//!
//! The encoder lives on the UI thread and is configured from the `Modes`
//! snapshot that came with the key's frame, not from a terminal handle: the
//! actor owns the terminal, and the frame already carries the cursor-key
//! mode and Kitty flags `ghostty_key_encoder_set_from_terminal` would read.
//! Keypad-application mode (DEC 66) and modifyOtherKeys are not part of
//! `Modes`, so those two stay at the library defaults.

use std::cell::RefCell;
use std::ffi::c_void;

use super::sys;
use crate::frame::Modes;
use crate::input::{Key, Modifiers};

thread_local! {
    /// One encoder per thread: `ghostty_key_encoder_new` allocates, and keys
    /// arrive one at a time on the UI thread. The handle is `!Send` FFI state,
    /// so it must not outlive its thread.
    static ENCODER: RefCell<Option<Encoder>> = const { RefCell::new(None) };
}

/// Encode one key press with the program's Kitty flags.
///
/// Returns `None` when the event has no terminal meaning (the library reports
/// zero bytes); callers treat that exactly like the xterm encoder's `None`.
pub fn encode_key(key: Key, mods: Modifiers, modes: Modes) -> Option<Vec<u8>> {
    ENCODER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let encoder = match slot.as_mut() {
            Some(encoder) => encoder,
            None => slot.insert(Encoder::new()?),
        };
        encoder.encode(key, mods, modes)
    })
}

struct Encoder {
    encoder: sys::GhosttyKeyEncoder,
    event: sys::GhosttyKeyEvent,
    /// Options already applied to the library encoder.
    app_cursor: bool,
    kitty: u8,
}

impl Encoder {
    fn new() -> Option<Self> {
        unsafe {
            let mut encoder: sys::GhosttyKeyEncoder = std::ptr::null_mut();
            if sys::ghostty_key_encoder_new(std::ptr::null(), &mut encoder) != sys::SUCCESS {
                return None;
            }
            let mut event: sys::GhosttyKeyEvent = std::ptr::null_mut();
            if sys::ghostty_key_event_new(std::ptr::null(), &mut event) != sys::SUCCESS {
                sys::ghostty_key_encoder_free(encoder);
                return None;
            }

            // Fixed policy, same as the xterm encoder: a plain `Alt+1` must
            // send ESC then `1` rather than swallow the Alt; Windows has no
            // macOS option key; Backspace emits 0x7f (DEC mode 67 is off).
            let alt_esc_prefix = true;
            sys::ghostty_key_encoder_set(
                encoder,
                sys::key_opt::ALT_ESC_PREFIX,
                &alt_esc_prefix as *const bool as *const c_void,
            );
            let macos_option_as_alt: i32 = 0;
            sys::ghostty_key_encoder_set(
                encoder,
                sys::key_opt::MACOS_OPTION_AS_ALT,
                &macos_option_as_alt as *const i32 as *const c_void,
            );
            let backarrow_key_mode = false;
            sys::ghostty_key_encoder_set(
                encoder,
                sys::key_opt::BACKARROW_KEY_MODE,
                &backarrow_key_mode as *const bool as *const c_void,
            );

            Some(Self {
                encoder,
                event,
                app_cursor: false,
                kitty: 0,
            })
        }
    }

    fn configure(&mut self, modes: Modes) {
        unsafe {
            if self.app_cursor != modes.app_cursor {
                let value = modes.app_cursor;
                sys::ghostty_key_encoder_set(
                    self.encoder,
                    sys::key_opt::CURSOR_KEY_APPLICATION,
                    &value as *const bool as *const c_void,
                );
                self.app_cursor = value;
            }
            if self.kitty != modes.kitty_keyboard {
                let value = modes.kitty_keyboard;
                sys::ghostty_key_encoder_set(
                    self.encoder,
                    sys::key_opt::KITTY_FLAGS,
                    &value as *const u8 as *const c_void,
                );
                self.kitty = value;
            }
        }
    }

    fn encode(&mut self, key: Key, mods: Modifiers, modes: Modes) -> Option<Vec<u8>> {
        self.configure(modes);

        let mut text_bytes = [0u8; 4];
        let (key_code, text_len, unshifted) = describe(key, &mut text_bytes)?;

        unsafe {
            sys::ghostty_key_event_set_action(self.event, sys::key::ACTION_PRESS);
            sys::ghostty_key_event_set_key(self.event, key_code);
            sys::ghostty_key_event_set_mods(self.event, ghostty_mods(mods));
            sys::ghostty_key_event_set_unshifted_codepoint(self.event, unshifted);
            // The library borrows the bytes only for this encode call.
            sys::ghostty_key_event_set_utf8(
                self.event,
                sys::GhosttyString {
                    ptr: text_bytes.as_ptr(),
                    len: text_len,
                },
            );

            let mut buffer = [0u8; 64];
            let mut written = 0usize;
            let mut result = sys::ghostty_key_encoder_encode(
                self.encoder,
                self.event,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut written,
            );
            if result == sys::OUT_OF_SPACE {
                let mut dynamic = vec![0u8; written];
                result = sys::ghostty_key_encoder_encode(
                    self.encoder,
                    self.event,
                    dynamic.as_mut_ptr(),
                    dynamic.len(),
                    &mut written,
                );
                if result != sys::SUCCESS || written == 0 {
                    return None;
                }
                dynamic.truncate(written);
                return Some(dynamic);
            }
            if result != sys::SUCCESS || written == 0 {
                return None;
            }
            Some(buffer[..written].to_vec())
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            sys::ghostty_key_event_free(self.event);
            sys::ghostty_key_encoder_free(self.encoder);
        }
    }
}

fn ghostty_mods(mods: Modifiers) -> u16 {
    let mut bits = 0;
    if mods.shift {
        bits |= sys::key::MODS_SHIFT;
    }
    if mods.ctrl {
        bits |= sys::key::MODS_CTRL;
    }
    if mods.alt {
        bits |= sys::key::MODS_ALT;
    }
    if mods.meta {
        bits |= sys::key::MODS_SUPER;
    }
    bits
}

/// Physical key code, the typed text (empty for a non-text key) and the
/// unshifted codepoint the protocol reports as the alternate key.
///
/// The physical key is derived from the character CobDeck already resolved:
/// `translate_key` hands over the unmodified key name (`keystroke.key`) and
/// the typed text (`key_char`), so `A` still arrives as `Key::Char('A')` with
/// Shift held. Layouts that produce a non-Latin character have no W3C key, so
/// they travel as `UNIDENTIFIED` plus the codepoint; the library encodes that
/// as `CSI <codepoint>;<mods>u`, which is what the protocol expects.
fn describe(key: Key, text: &mut [u8; 4]) -> Option<(i32, usize, u32)> {
    match key {
        Key::Char(ch) => {
            let (code, unshifted) = char_key(ch);
            let len = ch.encode_utf8(text).len();
            Some((code, len, unshifted as u32))
        }
        Key::Enter => Some((sys::key::ENTER, 0, 0)),
        Key::Tab => Some((sys::key::TAB, 0, 0)),
        Key::Backspace => Some((sys::key::BACKSPACE, 0, 0)),
        Key::Escape => Some((sys::key::ESCAPE, 0, 0)),
        Key::Up => Some((sys::key::ARROW_UP, 0, 0)),
        Key::Down => Some((sys::key::ARROW_DOWN, 0, 0)),
        Key::Left => Some((sys::key::ARROW_LEFT, 0, 0)),
        Key::Right => Some((sys::key::ARROW_RIGHT, 0, 0)),
        Key::Home => Some((sys::key::HOME, 0, 0)),
        Key::End => Some((sys::key::END, 0, 0)),
        Key::PageUp => Some((sys::key::PAGE_UP, 0, 0)),
        Key::PageDown => Some((sys::key::PAGE_DOWN, 0, 0)),
        Key::Insert => Some((sys::key::INSERT, 0, 0)),
        Key::Delete => Some((sys::key::DELETE, 0, 0)),
        Key::F(number) => (1..=24)
            .contains(&number)
            .then(|| (sys::key::F1 + i32::from(number) - 1, 0, 0)),
    }
}

/// W3C physical key and unshifted character for a typed character.
fn char_key(ch: char) -> (i32, char) {
    use sys::key;
    let lower = ch.to_ascii_lowercase();
    match lower {
        'a'..='z' => (key::A + (lower as i32 - 'a' as i32), lower),
        '0'..='9' => (key::DIGIT_0 + (lower as i32 - '0' as i32), lower),
        _ => match ch {
            ' ' => (key::SPACE, ' '),
            '`' | '~' => (key::BACKQUOTE, '`'),
            '\\' | '|' => (key::BACKSLASH, '\\'),
            '[' | '{' => (key::BRACKET_LEFT, '['),
            ']' | '}' => (key::BRACKET_RIGHT, ']'),
            ',' | '<' => (key::COMMA, ','),
            '=' | '+' => (key::EQUAL, '='),
            '-' | '_' => (key::MINUS, '-'),
            '.' | '>' => (key::PERIOD, '.'),
            '\'' | '"' => (key::QUOTE, '\''),
            ';' | ':' => (key::SEMICOLON, ';'),
            '/' | '?' => (key::SLASH, '/'),
            '!' => (key::DIGIT_0 + 1, '1'),
            '@' => (key::DIGIT_0 + 2, '2'),
            '#' => (key::DIGIT_0 + 3, '3'),
            '$' => (key::DIGIT_0 + 4, '4'),
            '%' => (key::DIGIT_0 + 5, '5'),
            '^' => (key::DIGIT_0 + 6, '6'),
            '&' => (key::DIGIT_0 + 7, '7'),
            '*' => (key::DIGIT_0 + 8, '8'),
            '(' => (key::DIGIT_0 + 9, '9'),
            ')' => (key::DIGIT_0, '0'),
            _ => (key::UNIDENTIFIED, ch),
        },
    }
}
