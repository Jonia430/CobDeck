//! Encoding of logical key, paste and mouse events into the byte sequences a
//! terminal program expects.
//!
//! This intentionally covers the common xterm protocol (including application
//! cursor keys and bracketed paste). Kitty's keyboard protocol is not
//! implemented: the emulator's `kitty_keyboard` option is off, so the
//! sequences are consumed but never reported.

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

/// Wrap pasted text for bracketed-paste aware programs.
///
/// ESC is stripped from the payload: a pasted `ESC[201~` would otherwise end
/// the bracket early and turn the rest of the clipboard into keystrokes.
pub fn encode_paste(text: &str, modes: Modes) -> Vec<u8> {
    if modes.bracketed_paste {
        let mut out = Vec::with_capacity(text.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend(text.bytes().filter(|byte| *byte != 0x1b));
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.as_bytes().to_vec()
    }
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
