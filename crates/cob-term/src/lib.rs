//! cob-term — a backend-agnostic terminal core.
//!
//! It wraps a VT emulator (libghostty-vt when the target can link it,
//! alacritty_terminal otherwise) and exposes:
//!
//! - an ordered `Terminal` that is fed bytes and resized on one thread,
//! - immutable `Frame` snapshots for a renderer,
//! - xterm/VT key/paste/mouse encoders.
//!
//! The important invariant is that no other component ever replays output or
//! keeps a second terminal grid. That is what keeps a flooded session coherent
//! while the window is being resized.

mod color;
mod frame;
#[cfg(vt_ghostty_backend)]
mod ghostty;
mod input;
#[cfg(not(vt_ghostty_backend))]
mod terminal;

pub use color::{Palette, Rgb};
pub use frame::{Cursor, CursorShape, Frame, FrameCell, Modes, MouseMode, Style};
#[cfg(vt_ghostty_backend)]
pub use ghostty::terminal::{SearchMatch, Terminal, TerminalOutput};
pub use input::{
    Key, Modifiers, MouseButton, MouseKind, encode_key, encode_mouse, encode_paste, encode_text,
};
#[cfg(not(vt_ghostty_backend))]
pub use terminal::{SearchMatch, Terminal, TerminalOutput};

/// Which VT kernel this build actually linked.
///
/// The build script emits `vt_ghostty_backend` only when the `vt-ghostty`
/// feature is on *and* the target has a usable libghostty-vt library; other
/// targets fall back to alacritty with a build warning. Anything that reports
/// the kernel (Settings > About) or branches on backend-specific behaviour
/// must read this, not `cfg!(feature = "vt-ghostty")`.
pub const GHOSTTY_BACKEND: bool = cfg!(vt_ghostty_backend);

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
