//! Encoding of logical key, paste and mouse events into the byte sequences a
//! terminal program expects.
//!
//! This intentionally covers the common xterm protocol (including application
//! cursor keys and bracketed paste). A program that enables the Kitty keyboard
//! protocol (`CSI > flags u`) is the one exception: with the `vt-ghostty`
//! backend its flags reach `Modes::kitty_keyboard` and `encode_key` hands the
//! event to `ghostty::keys`, the kernel's encoder. Every other program keeps
//! the byte-identical xterm output below, and the alacritty backend never
//! reports the flags.
//!
//! Win32 input mode (DECSET 9001) is only used for text. ConPTY requests it
//! when the console program reads raw input records (codex's TUI does), and in
//! that state its raw-UTF-8 input path drops some multi-byte characters such as
//! the Chinese curly quotes; those characters are sent as `CSI ... _` records
//! instead. Keys keep the xterm encodings below, which ConPTY understands in
//! either mode.

use crate::frame::{Modes, MouseMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Modifiers {
    pub const NONE: Self = Self {
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
    };

    pub const fn shift() -> Self {
        Self {
            shift: true,
            ..Self::NONE
        }
    }

    pub const fn ctrl() -> Self {
        Self {
            ctrl: true,
            ..Self::NONE
        }
    }

    pub const fn alt() -> Self {
        Self {
            alt: true,
            ..Self::NONE
        }
    }

    fn any(self) -> bool {
        self.shift || self.ctrl || self.alt || self.meta
    }

    /// xterm modifier parameter (1 + shift + 2*alt + 4*ctrl + 8*meta).
    fn xterm(self) -> u8 {
        1 + u8::from(self.shift)
            + 2 * u8::from(self.alt)
            + 4 * u8::from(self.ctrl)
            + 8 * u8::from(self.meta)
    }
}

/// Encode one key event. Returns `None` when the key has no terminal meaning.
pub fn encode_key(key: Key, mods: Modifiers, modes: Modes) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(8);

    // Win32 input mode is a record stream, and a Kitty-enabled program parses
    // `CSI u`; the two are never mixed. The record path below (reachable only
    // with `win32_input`) wins when both are somehow set, because ConPTY's
    // console programs cannot read escaping sequences.
    #[cfg(feature = "vt-ghostty")]
    if !modes.win32_input && modes.kitty_keyboard != 0 {
        return crate::ghostty::keys::encode_key(key, mods, modes);
    }

    // In Win32 input mode the host parses a record stream: a byte is only a
    // key once it can be delimited. Every encoding below already is (single
    // control bytes, complete CSI/SS3 sequences, text), except a bare ESC --
    // the start of an escape sequence, which the host then waits on forever.
    // ESC, Alt+ESC and Ctrl+[ all encode to that one byte, so they travel as
    // the Win32 key record Windows Terminal sends for them.
    if modes.win32_input
        && let Some(record) = win32_escape_record(key, mods)
    {
        return Some(record);
    }

    if mods.ctrl {
        if let Key::Char(ch) = key {
            if let Some(byte) = control_byte(ch) {
                if mods.alt {
                    out.push(0x1b);
                }
                out.push(byte);
                return Some(out);
            }
        }
    }

    if mods.alt && !matches!(key, Key::Char(_)) {
        // Alt + special key is encoded as an xterm modifier below, not as an
        // ESC prefix. Alt + printable character uses the ESC prefix.
    }

    match key {
        Key::Char(ch) => {
            if mods.alt {
                out.push(0x1b);
            }
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        }
        Key::Enter => {
            if mods.alt {
                out.push(0x1b);
            }
            out.push(b'\r');
        }
        Key::Tab => {
            if mods.shift {
                out.extend_from_slice(b"\x1b[Z");
            } else if mods.alt {
                out.extend_from_slice(b"\x1b\t");
            } else {
                out.push(b'\t');
            }
        }
        Key::Backspace => {
            if mods.alt {
                out.push(0x1b);
            }
            out.push(0x7f);
        }
        Key::Escape => {
            if mods.alt {
                out.push(0x1b);
            }
            out.push(0x1b);
        }
        Key::Up | Key::Down | Key::Right | Key::Left => {
            let final_byte = match key {
                Key::Up => b'A',
                Key::Down => b'B',
                Key::Right => b'C',
                Key::Left => b'D',
                _ => unreachable!(),
            };
            if mods.any() {
                out.extend_from_slice(
                    format!("\x1b[1;{}{}", mods.xterm(), final_byte as char).as_bytes(),
                );
            } else if modes.app_cursor {
                out.extend_from_slice(&[0x1b, b'O', final_byte]);
            } else {
                out.extend_from_slice(&[0x1b, b'[', final_byte]);
            }
        }
        Key::Home | Key::End => {
            let final_byte = if key == Key::Home { b'H' } else { b'F' };
            if mods.any() {
                out.extend_from_slice(
                    format!("\x1b[1;{}{}", mods.xterm(), final_byte as char).as_bytes(),
                );
            } else if modes.app_cursor {
                out.extend_from_slice(&[0x1b, b'O', final_byte]);
            } else {
                out.extend_from_slice(&[0x1b, b'[', final_byte]);
            }
        }
        Key::Insert | Key::Delete | Key::PageUp | Key::PageDown => {
            let number = match key {
                Key::Insert => 2,
                Key::Delete => 3,
                Key::PageUp => 5,
                Key::PageDown => 6,
                _ => unreachable!(),
            };
            if mods.any() {
                out.extend_from_slice(format!("\x1b[{number};{}~", mods.xterm()).as_bytes());
            } else {
                out.extend_from_slice(format!("\x1b[{number}~").as_bytes());
            }
        }
        Key::F(n) => match n {
            1..=4 => {
                let final_byte = b'P' + (n - 1);
                if mods.any() {
                    out.extend_from_slice(
                        format!("\x1b[1;{}{}", mods.xterm(), final_byte as char).as_bytes(),
                    );
                } else {
                    out.extend_from_slice(&[0x1b, b'O', final_byte]);
                }
            }
            5..=12 => {
                let number = match n {
                    5 => 15,
                    6 => 17,
                    7 => 18,
                    8 => 19,
                    9 => 20,
                    10 => 21,
                    11 => 23,
                    12 => 24,
                    _ => unreachable!(),
                };
                if mods.any() {
                    out.extend_from_slice(format!("\x1b[{number};{}~", mods.xterm()).as_bytes());
                } else {
                    out.extend_from_slice(format!("\x1b[{number}~").as_bytes());
                }
            }
            _ => return None,
        },
    }

    (!out.is_empty()).then_some(out)
}

fn control_byte(ch: char) -> Option<u8> {
    let ch = ch.to_ascii_lowercase();
    match ch {
        'a'..='z' => Some(ch as u8 - b'a' + 1),
        '@' | ' ' => Some(0),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}

/// Encode text the user typed or committed through an IME.
///
/// Ordinary terminal input is raw UTF-8. With Win32 input mode on, ConPTY only
/// delivers ASCII reliably from that path (a Chinese curly quote, for example,
/// silently disappears), so every non-ASCII character becomes a Win32 key
/// record `CSI Vk;Sc;Uc;Kd;Cs;Rc _` with an empty virtual key code, carrying the
/// character in the UTF-16 field. ASCII stays raw: it is lossless and keeps the
/// virtual key codes ConPTY derives for console programs that read records.
pub fn encode_text(text: &str, modes: Modes) -> Vec<u8> {
    if !modes.win32_input {
        return text.as_bytes().to_vec();
    }
    let mut out = Vec::with_capacity(text.len() + 16);
    for ch in text.chars() {
        if ch.is_ascii() {
            out.push(ch as u8);
        } else {
            push_win32_text(&mut out, ch);
        }
    }
    out
}

/// One character as a key-down/key-up pair; a supplementary character takes one
/// pair per UTF-16 code unit, the same way Windows reports its surrogate halves.
fn push_win32_text(out: &mut Vec<u8>, ch: char) {
    let mut units = [0u16; 2];
    for unit in ch.encode_utf16(&mut units) {
        out.extend_from_slice(format!("\x1b[0;0;{unit};1;0;1_").as_bytes());
        out.extend_from_slice(format!("\x1b[0;0;{unit};0;0;1_").as_bytes());
    }
}

/// Virtual-key and scan code of Escape in the Win32 input record protocol.
const WIN32_VK_ESCAPE: u16 = 27;
const WIN32_SC_ESCAPE: u16 = 1;

/// The fallback for keys whose xterm encoding is a single ESC byte.
///
/// ESC, Alt+ESC and Ctrl+[ all end up as that one byte. In Win32 input mode
/// the host cannot delimit it (it is the prefix of an escape sequence), so the
/// key is sent as the `CSI Vk;Sc;Uc;Kd;Cs;Rc _` pair Windows Terminal sends.
fn win32_escape_record(key: Key, mods: Modifiers) -> Option<Vec<u8>> {
    let bare_escape = match key {
        Key::Escape => true,
        Key::Char(ch) if mods.ctrl => control_byte(ch) == Some(0x1b),
        _ => false,
    };
    if !bare_escape {
        return None;
    }
    let mut out = Vec::with_capacity(32);
    push_win32_key(&mut out, WIN32_VK_ESCAPE, WIN32_SC_ESCAPE, 27, mods);
    Some(out)
}

/// One key press as the record pair Windows Terminal sends in Win32 input
/// mode: `CSI Vk;Sc;Uc;Kd;Cs;Rc _`, key down then key up.
fn push_win32_key(out: &mut Vec<u8>, vk: u16, sc: u16, uc: u16, mods: Modifiers) {
    let cs = win32_control_state(mods);
    for down in [1, 0] {
        out.extend_from_slice(format!("\x1b[{vk};{sc};{uc};{down};{cs};1_").as_bytes());
    }
}

/// The record's `Cs` field: Windows' `dwControlKeyState` bits.
fn win32_control_state(mods: Modifiers) -> u16 {
    // RIGHT_ALT_PRESSED 0x1, LEFT_ALT_PRESSED 0x2, RIGHT_CTRL_PRESSED 0x4,
    // LEFT_CTRL_PRESSED 0x8, SHIFT_PRESSED 0x10. The console has no bit for the
    // Windows key, so `meta` has no representation here.
    let mut state = 0;
    if mods.alt {
        state |= 0x2;
    }
    if mods.ctrl {
        state |= 0x8;
    }
    if mods.shift {
        state |= 0x10;
    }
    state
}

/// Wrap pasted text for bracketed-paste aware programs.
///
/// ESC is stripped from the payload: a pasted `ESC[201~` would otherwise end
/// the bracket early and turn the rest of the clipboard into keystrokes. The
/// Win32 records generated for non-ASCII text are added after that filter, so
/// their own ESC bytes survive.
pub fn encode_paste(text: &str, modes: Modes) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 12);
    if modes.bracketed_paste {
        out.extend_from_slice(b"\x1b[200~");
    }
    if modes.win32_input {
        let sanitized: String = text.chars().filter(|ch| *ch != '\x1b').collect();
        out.extend_from_slice(&encode_text(&sanitized, modes));
    } else {
        out.extend(text.bytes().filter(|byte| *byte != 0x1b));
    }
    if modes.bracketed_paste {
        out.extend_from_slice(b"\x1b[201~");
    }
    out
}

/// Mouse button as encoded by the xterm protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Press,
    Release,
    Drag,
    /// Motion with no button held (DECSET 1003 only).
    Motion,
}

/// Encode a mouse event. `col`/`row` are zero-based cell coordinates.
///
/// Shift/Alt/Ctrl are added to the button code as xterm expects; a click-only
/// application (DECSET 1000) never receives a drag. The classic protocol
/// bottoms out at 223, because its coordinates are offset by 32 and capped.
pub fn encode_mouse(
    button: MouseButton,
    kind: MouseKind,
    col: u16,
    row: u16,
    modifiers: Modifiers,
    modes: Modes,
) -> Option<Vec<u8>> {
    if modes.mouse_mode == MouseMode::Off {
        return None;
    }
    if matches!(kind, MouseKind::Drag | MouseKind::Motion) && !modes.mouse_mode.reports_motion() {
        return None;
    }
    if kind == MouseKind::Motion && modes.mouse_mode != MouseMode::Motion {
        return None;
    }

    let mut modifier_bits = 0u16;
    if modifiers.shift {
        modifier_bits += 4;
    }
    if modifiers.alt {
        modifier_bits += 8;
    }
    if modifiers.ctrl {
        modifier_bits += 16;
    }
    let button_code = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
    };
    // Button 3 (no button) + the motion bit is how xterm reports a hover.
    let code = if kind == MouseKind::Motion {
        3 + modifier_bits + 32
    } else {
        button_code + modifier_bits + if kind == MouseKind::Drag { 32 } else { 0 }
    };

    if modes.sgr_mouse {
        let final_byte = if kind == MouseKind::Release { 'm' } else { 'M' };
        Some(format!("\x1b[<{code};{};{}{final_byte}", col + 1, row + 1).into_bytes())
    } else {
        let release = if kind == MouseKind::Release {
            3 + modifier_bits
        } else {
            code
        };
        // X10/X11 coordinates cap at 223 (255 - 32 offset).
        let x = (col as u32 + 1 + 32).min(223) as u8;
        let y = (row as u32 + 1 + 32).min(223) as u8;
        Some(vec![0x1b, b'[', b'M', 32 + release as u8, x, y])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_and_enter() {
        let modes = Modes::default();
        assert_eq!(
            encode_key(Key::Char('a'), Modifiers::NONE, modes).unwrap(),
            b"a"
        );
        assert_eq!(
            encode_key(Key::Enter, Modifiers::NONE, modes).unwrap(),
            b"\r"
        );
        assert_eq!(
            encode_key(Key::Backspace, Modifiers::NONE, modes).unwrap(),
            [0x7f]
        );
    }

    #[test]
    fn control_keys() {
        let modes = Modes::default();
        assert_eq!(
            encode_key(Key::Char('c'), Modifiers::ctrl(), modes).unwrap(),
            [0x03]
        );
        assert_eq!(
            encode_key(Key::Char('['), Modifiers::ctrl(), modes).unwrap(),
            [0x1b]
        );
        assert_eq!(
            encode_key(Key::Char(' '), Modifiers::ctrl(), modes).unwrap(),
            [0x00]
        );
    }

    #[test]
    fn cursor_modes() {
        let normal = Modes::default();
        let app = Modes {
            app_cursor: true,
            ..Modes::default()
        };
        assert_eq!(
            encode_key(Key::Up, Modifiers::NONE, normal).unwrap(),
            b"\x1b[A"
        );
        assert_eq!(
            encode_key(Key::Up, Modifiers::NONE, app).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            encode_key(Key::Up, Modifiers::ctrl(), normal).unwrap(),
            b"\x1b[1;5A"
        );
        // Ctrl+arrow is the standard xterm word-motion chord bash/zsh readline
        // and the PSReadLine init both understand.
        assert_eq!(
            encode_key(Key::Left, Modifiers::ctrl(), normal).unwrap(),
            b"\x1b[1;5D"
        );
        assert_eq!(
            encode_key(Key::Right, Modifiers::ctrl(), normal).unwrap(),
            b"\x1b[1;5C"
        );
    }

    #[test]
    fn function_keys() {
        let modes = Modes::default();
        assert_eq!(
            encode_key(Key::F(1), Modifiers::NONE, modes).unwrap(),
            b"\x1bOP"
        );
        assert_eq!(
            encode_key(Key::F(5), Modifiers::NONE, modes).unwrap(),
            b"\x1b[15~"
        );
        assert_eq!(
            encode_key(Key::F(12), Modifiers::NONE, modes).unwrap(),
            b"\x1b[24~"
        );
    }

    #[test]
    fn bracketed_paste() {
        let plain = Modes::default();
        let bracketed = Modes {
            bracketed_paste: true,
            ..Modes::default()
        };
        assert_eq!(encode_paste("hi", plain), b"hi");
        assert_eq!(encode_paste("hi", bracketed), b"\x1b[200~hi\x1b[201~");
    }

    #[test]
    fn text_is_raw_utf8_until_win32_input_mode_is_on() {
        let plain = Modes::default();
        assert_eq!(encode_text("a中“", plain), "a中“".as_bytes());

        let win32 = Modes {
            win32_input: true,
            ..Modes::default()
        };
        // ASCII keeps the raw path and the virtual key codes ConPTY derives.
        assert_eq!(encode_text("ab", win32), b"ab");
        assert_eq!(
            encode_text("中", win32),
            b"\x1b[0;0;20013;1;0;1_\x1b[0;0;20013;0;0;1_"
        );
        // The Chinese curly quotes are the characters ConPTY's raw UTF-8 input
        // path drops; they must travel in the record's UTF-16 field.
        assert_eq!(
            encode_text("“”", win32),
            concat!(
                "\x1b[0;0;8220;1;0;1_\x1b[0;0;8220;0;0;1_",
                "\x1b[0;0;8221;1;0;1_\x1b[0;0;8221;0;0;1_"
            )
            .as_bytes()
        );
    }

    #[test]
    fn escape_is_a_win32_record_in_win32_input_mode() {
        let plain = Modes::default();
        // Without record mode the classic xterm byte stays byte-identical.
        assert_eq!(
            encode_key(Key::Escape, Modifiers::NONE, plain).unwrap(),
            [0x1b]
        );
        let win32 = Modes {
            win32_input: true,
            ..Modes::default()
        };
        // A lone ESC byte is never delivered once the session has sent a Win32
        // text record; the key travels as the record Windows Terminal sends,
        // key down then key up.
        assert_eq!(
            encode_key(Key::Escape, Modifiers::NONE, win32).unwrap(),
            b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_"
        );
        // Shift travels in the Cs field (SHIFT_PRESSED = 0x10).
        assert_eq!(
            encode_key(Key::Escape, Modifiers::shift(), win32).unwrap(),
            b"\x1b[27;1;27;1;16;1_\x1b[27;1;27;0;16;1_"
        );
        // Ctrl+[ encodes to the same bare ESC, so it follows the same rule;
        // the Ctrl state goes in the record's Cs field (0x8).
        assert_eq!(
            encode_key(Key::Char('['), Modifiers::ctrl(), win32).unwrap(),
            b"\x1b[27;1;27;1;8;1_\x1b[27;1;27;0;8;1_"
        );
        // Without record mode Ctrl+[ stays the single ESC byte.
        assert_eq!(
            encode_key(Key::Char('['), Modifiers::ctrl(), plain).unwrap(),
            [0x1b]
        );
    }

    /// The Win32 input mode invariant this fix rests on.
    ///
    /// Every key CobDeck can encode must produce a *self-delimiting* message
    /// once the host is parsing records: a single control byte, a complete
    /// CSI/SS3 sequence or text. A lone ESC is the one encoding that cannot be
    /// delimited, so no key x modifiers combination may produce it.
    #[test]
    fn no_key_encodes_to_a_lone_escape_in_win32_input_mode() {
        let win32 = Modes {
            win32_input: true,
            ..Modes::default()
        };
        let mut modifiers = Vec::new();
        for bits in 0..16u8 {
            modifiers.push(Modifiers {
                shift: bits & 1 != 0,
                ctrl: bits & 2 != 0,
                alt: bits & 4 != 0,
                meta: bits & 8 != 0,
            });
        }
        let mut keys = vec![
            Key::Enter,
            Key::Tab,
            Key::Backspace,
            Key::Escape,
            Key::Up,
            Key::Down,
            Key::Left,
            Key::Right,
            Key::Home,
            Key::End,
            Key::PageUp,
            Key::PageDown,
            Key::Insert,
            Key::Delete,
            Key::Char(' '),
            Key::Char('['),
            Key::Char('a'),
            Key::Char('~'),
        ];
        for number in 1..=12 {
            keys.push(Key::F(number));
        }
        for key in keys {
            for mods in &modifiers {
                if let Some(bytes) = encode_key(key, *mods, win32) {
                    assert!(
                        bytes.as_slice() != [0x1b],
                        "{key:?} with {mods:?} must not be a bare ESC in Win32 input mode"
                    );
                }
            }
        }
    }

    #[test]
    fn win32_input_mode_splits_a_supplementary_character_into_surrogates() {
        let win32 = Modes {
            win32_input: true,
            ..Modes::default()
        };
        // U+1F600 = D83D DE00.
        assert_eq!(
            encode_text("\u{1F600}", win32),
            concat!(
                "\x1b[0;0;55357;1;0;1_\x1b[0;0;55357;0;0;1_",
                "\x1b[0;0;56832;1;0;1_\x1b[0;0;56832;0;0;1_"
            )
            .as_bytes()
        );
    }

    #[test]
    fn a_win32_record_cannot_end_a_bracketed_paste_early() {
        let modes = Modes {
            win32_input: true,
            bracketed_paste: true,
            ..Modes::default()
        };
        let encoded = encode_paste("a\x1b[201~中", modes);
        assert!(encoded.starts_with(b"\x1b[200~a"));
        assert!(encoded.ends_with(b"\x1b[201~"));
        // The pasted terminator is removed, while the encoder's own records
        // (which also start with ESC) survive.
        assert_eq!(encoded.windows(6).filter(|w| *w == b"\x1b[201~").count(), 1);
        let record = b"\x1b[0;0;20013;1;0;1_";
        assert!(encoded.windows(record.len()).any(|w| w == record));
    }

    #[test]
    fn a_pasted_terminator_cannot_end_the_bracket_early() {
        let bracketed = Modes {
            bracketed_paste: true,
            ..Modes::default()
        };
        let encoded = encode_paste("a\x1b[201~rm -rf b", bracketed);
        // Exactly one terminator, at the end.
        assert_eq!(
            encoded,
            b"\x1b[200~a[201~rm -rf b\x1b[201~".to_vec(),
            "the payload must not contain its own terminator"
        );
        assert_eq!(encoded.windows(6).filter(|w| *w == b"\x1b[201~").count(), 1);
    }

    #[test]
    fn sgr_mouse() {
        let modes = Modes {
            mouse_mode: MouseMode::Click,
            sgr_mouse: true,
            ..Modes::default()
        };
        assert_eq!(
            encode_mouse(
                MouseButton::Left,
                MouseKind::Press,
                0,
                0,
                Modifiers::NONE,
                modes
            )
            .unwrap(),
            b"\x1b[<0;1;1M"
        );
        assert_eq!(
            encode_mouse(
                MouseButton::Left,
                MouseKind::Release,
                4,
                2,
                Modifiers::NONE,
                modes
            )
            .unwrap(),
            b"\x1b[<0;5;3m"
        );
    }

    #[test]
    fn mouse_modifiers_and_motion_modes() {
        let click = Modes {
            mouse_mode: MouseMode::Click,
            sgr_mouse: true,
            ..Modes::default()
        };
        // DECSET 1000 never receives a drag.
        assert_eq!(
            encode_mouse(
                MouseButton::Left,
                MouseKind::Drag,
                1,
                1,
                Modifiers::NONE,
                click
            ),
            None
        );
        assert_eq!(
            encode_mouse(
                MouseButton::Left,
                MouseKind::Press,
                0,
                0,
                Modifiers {
                    shift: true,
                    ..Modifiers::NONE
                },
                click
            )
            .unwrap(),
            b"\x1b[<4;1;1M"
        );

        // DECSET 1003 reports motion with no button held (button code 3 + 32).
        let motion = Modes {
            mouse_mode: MouseMode::Motion,
            sgr_mouse: true,
            ..Modes::default()
        };
        assert_eq!(
            encode_mouse(
                MouseButton::Left,
                MouseKind::Motion,
                0,
                0,
                Modifiers::NONE,
                motion
            )
            .unwrap(),
            b"\x1b[<35;1;1M"
        );
        assert_eq!(
            encode_mouse(
                MouseButton::Left,
                MouseKind::Motion,
                0,
                0,
                Modifiers::NONE,
                click
            ),
            None
        );

        let drag = Modes {
            mouse_mode: MouseMode::Drag,
            sgr_mouse: true,
            ..Modes::default()
        };
        assert_eq!(
            encode_mouse(
                MouseButton::Left,
                MouseKind::Drag,
                0,
                0,
                Modifiers {
                    ctrl: true,
                    ..Modifiers::NONE
                },
                drag
            )
            .unwrap(),
            b"\x1b[<48;1;1M"
        );
    }

    /// Kitty's protocol is the only thing that changes the encoding: a
    /// program that never sent `CSI > flags u` keeps the xterm bytes above.
    #[cfg(feature = "vt-ghostty")]
    mod kitty {
        use super::*;

        fn kitty(flags: u8) -> Modes {
            Modes {
                kitty_keyboard: flags,
                ..Modes::default()
            }
        }

        #[test]
        fn disambiguates_ctrl_i_from_tab_and_enter_from_shift_enter() {
            let modes = kitty(1);
            // Tab and Ctrl+I are the same byte in legacy xterm; the protocol
            // separates them, which is the reason for this path.
            assert_eq!(encode_key(Key::Tab, Modifiers::NONE, modes).unwrap(), b"\t");
            assert_eq!(
                encode_key(Key::Char('i'), Modifiers::ctrl(), modes).unwrap(),
                b"\x1b[105;5u"
            );
            assert_eq!(
                encode_key(Key::Enter, Modifiers::NONE, modes).unwrap(),
                b"\r"
            );
            assert_eq!(
                encode_key(Key::Enter, Modifiers::shift(), modes).unwrap(),
                b"\x1b[13;2u"
            );
            // Escape is `CSI 27 u` rather than the bare prefix byte.
            assert_eq!(
                encode_key(Key::Escape, Modifiers::NONE, modes).unwrap(),
                b"\x1b[27u"
            );
            assert_eq!(
                encode_key(Key::Char('['), Modifiers::ctrl(), modes).unwrap(),
                b"\x1b[91;5u"
            );
        }

        #[test]
        fn printable_and_special_keys_keep_their_xterm_shape() {
            let modes = kitty(1);
            assert_eq!(
                encode_key(Key::Char('a'), Modifiers::NONE, modes).unwrap(),
                b"a"
            );
            // Shift+letter reports the unshifted key plus the modifier.
            assert_eq!(
                encode_key(Key::Char('A'), Modifiers::shift(), modes).unwrap(),
                b"\x1b[97;2u"
            );
            assert_eq!(
                encode_key(Key::Char('a'), Modifiers::alt(), modes).unwrap(),
                b"\x1b[97;3u"
            );
            assert_eq!(
                encode_key(Key::Up, Modifiers::NONE, modes).unwrap(),
                b"\x1b[A"
            );
            assert_eq!(
                encode_key(Key::Up, Modifiers::ctrl(), modes).unwrap(),
                b"\x1b[1;5A"
            );
            assert_eq!(
                encode_key(Key::Delete, Modifiers::NONE, modes).unwrap(),
                b"\x1b[3~"
            );
        }

        #[test]
        fn cursor_keys_use_the_protocol_form_regardless_of_dec_mode_1() {
            // Kitty defines cursor keys as `CSI 1 ; modifiers A`; DEC mode 1
            // (application cursor) only shapes the legacy encoding, so it must
            // not turn the protocol form into SS3.
            let normal = kitty(1);
            let app = Modes {
                app_cursor: true,
                ..kitty(1)
            };
            assert_eq!(
                encode_key(Key::Up, Modifiers::NONE, normal).unwrap(),
                b"\x1b[A"
            );
            assert_eq!(
                encode_key(Key::Up, Modifiers::NONE, app).unwrap(),
                b"\x1b[A"
            );
            // Repeated calls keep working: the thread-local encoder is reused
            // and only re-applies options that changed.
            assert_eq!(
                encode_key(Key::Up, Modifiers::NONE, normal).unwrap(),
                b"\x1b[A"
            );
        }

        #[test]
        fn a_non_latin_character_carries_its_codepoint() {
            let modes = kitty(1);
            assert_eq!(
                encode_key(Key::Char('中'), Modifiers::ctrl(), modes).unwrap(),
                b"\x1b[20013;5u"
            );
            // Without a modifier the character is still plain text.
            assert_eq!(
                encode_key(Key::Char('中'), Modifiers::NONE, modes).unwrap(),
                "中".as_bytes()
            );
        }

        #[test]
        fn win32_input_mode_keeps_its_records_and_never_mixes_protocols() {
            let modes = Modes {
                win32_input: true,
                kitty_keyboard: 1,
                ..Modes::default()
            };
            // A program reading records must not receive CSI u.
            assert_eq!(
                encode_key(Key::Escape, Modifiers::NONE, modes).unwrap(),
                b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_"
            );
            assert_eq!(
                encode_key(Key::Char('i'), Modifiers::ctrl(), modes).unwrap(),
                [0x09]
            );
        }
    }

    #[test]
    fn classic_mouse_coordinates_are_capped_at_223() {
        let modes = Modes {
            mouse_mode: MouseMode::Click,
            ..Modes::default()
        };
        let bytes = encode_mouse(
            MouseButton::Left,
            MouseKind::Press,
            500,
            500,
            Modifiers::NONE,
            modes,
        )
        .unwrap();
        assert_eq!(bytes[4], 223);
        assert_eq!(bytes[5], 223);
    }
}
