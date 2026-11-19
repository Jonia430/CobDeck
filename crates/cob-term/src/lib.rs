//! cob-term — a backend-agnostic terminal core.
//!
//! It wraps a VT emulator (alacritty_terminal) and exposes:
//!
//! - an ordered `Terminal` that is fed bytes and resized on one thread,
//! - immutable `Frame` snapshots for a renderer,
//! - xterm key/paste/mouse encoders.
//!
//! The important invariant is that no other component ever replays output or
//! keeps a second terminal grid. That is what keeps a flooded session coherent
//! while the window is being resized.

mod color;
mod frame;
mod input;
mod terminal;

pub use color::{Palette, Rgb};
pub use frame::{Cursor, CursorShape, Frame, FrameCell, Modes, MouseMode, Style};
pub use input::{
    Key, Modifiers, MouseButton, MouseKind, encode_key, encode_mouse, encode_paste, encode_text,
};
pub use terminal::{SearchMatch, Terminal, TerminalOutput};
