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
/// Ghostty is requested by default. The build script emits
/// `vt_ghostty_backend` only when the target has a usable libghostty-vt
/// library; a missing library fails the build. The alacritty path exists only
/// when `COBDECK_TERM_BACKEND=alacritty` is explicitly set for migration
/// verification. Anything that reports the kernel (Settings > About) or
/// branches on backend-specific behaviour must read this, not
/// `cfg!(feature = "vt-ghostty")`.
pub const GHOSTTY_BACKEND: bool = cfg!(vt_ghostty_backend);

/// Backend-neutral construction options.
///
/// `resize_pull_scrollback` decides whether growing the viewport pulls lines
/// back out of scrollback. ConPTY must keep `false` (the Windows host appends
/// blank rows instead) or resizing re-plays history; Unix PTYs and SSH keep
/// `true`.
///
/// `black_background_is_default` paints an explicit ANSI black background as
/// the default background. Windows' inbox console host renders the console's
/// legacy "grey on black" default attribute as a 16-colour VT value, so
/// PowerShell's line editor asks for `SGR 40` on every cell it repaints. When a
/// theme's ANSI 0 differs from the terminal background, that paints a visible
/// band across the input line, and the band outlives Backspace: PSReadLine only
/// re-sends the shortened line, so the cells it no longer covers keep the
/// background of the previous repaint. Windows Terminal normalises those
/// legacy values for PowerShell (microsoft/terminal#6698, #6810); this is the
/// same rule on our side of the wire, and it is the terminal's only way to
/// survive a host that still emits them. Local Windows PowerShell panes set it;
/// every other session keeps the writer's explicit colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalOptions {
    pub resize_pull_scrollback: bool,
    pub black_background_is_default: bool,
}

impl Default for TerminalOptions {
    fn default() -> Self {
        Self {
            resize_pull_scrollback: true,
            black_background_is_default: false,
        }
    }
}
