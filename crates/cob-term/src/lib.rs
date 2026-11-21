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
#[cfg(feature = "vt-ghostty")]
mod ghostty;
mod input;
#[cfg(not(feature = "vt-ghostty"))]
mod terminal;

pub use color::{Palette, Rgb};
pub use frame::{Cursor, CursorShape, Frame, FrameCell, Modes, MouseMode, Style};
#[cfg(feature = "vt-ghostty")]
pub use ghostty::terminal::{SearchMatch, Terminal, TerminalOutput};
pub use input::{
    Key, Modifiers, MouseButton, MouseKind, encode_key, encode_mouse, encode_paste, encode_text,
};
#[cfg(not(feature = "vt-ghostty"))]
pub use terminal::{SearchMatch, Terminal, TerminalOutput};

/// Backend-neutral construction options.
///
/// `resize_pull_scrollback` decides whether growing the viewport pulls lines
/// back out of scrollback. ConPTY must keep `false` (the Windows host appends
/// blank rows instead) or resizing re-plays history; Unix PTYs and SSH keep
/// `true`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalOptions {
    pub resize_pull_scrollback: bool,
}

impl Default for TerminalOptions {
    fn default() -> Self {
        Self {
            resize_pull_scrollback: true,
        }
    }
}
