//! Session orchestration.
//!
//! Each session owns exactly one thread that feeds a [`cob_term_core::Terminal`].
//! PTY/SSH output, keyboard input and window resizes all go through that
//! thread's queue. The UI receives immutable frames and never parses bytes,
//! which is what keeps fast output and live resizes coherent.

mod actor;
#[cfg(windows)]
mod console_input;
mod osc;
mod process;
mod process_tree;
mod projection;
mod shell;

use std::path::PathBuf;
use std::time::Duration;

pub use actor::{
    Feed, FeedSender, FrameSink, SearchSnapshot, SessionEvent, SessionEvents, SessionHandle,
    SessionId, SessionKind, StreamCommand, StreamPeer, spawn_local, spawn_stream,
};
/// Default interval between local process-tree probes.
pub use process::{PROCESS_POLL, ProcessActivity};
pub use projection::{ProjectionCommand, ProjectionPeer, spawn_projection};
/// The single POSIX quoting rule shared by shell integration scripts and the
/// remote command lines the UI builds.
pub use shell::posix_quote;

/// How to start a local session.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// Program to run. `None` picks the user's login shell.
    pub program: Option<String>,
    /// Arguments for `program`.
    pub args: Vec<String>,
    /// Working directory. `None` inherits the app's directory.
    pub cwd: Option<PathBuf>,
    /// Extra environment variables for the child only.
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    pub scrollback: usize,
    /// Display name in the sidebar.
    pub label: String,
    /// Colours every cell is resolved with. The UI pushes theme changes later
    /// with [`SessionHandle::set_palette`].
    pub palette: cob_term_core::Palette,
    /// Agent definitions already resolved from the user's settings (built-in,
    /// custom and disabled). `None` keeps the built-in defaults; the process
    /// watcher must see the same list as the UI or a custom agent is never
    /// attributed and a disabled one still is.
    pub agents: Option<Vec<cob_agent::RegistryAgent>>,
    /// Interval between local process-tree probes. A software-rendered UI
    /// raises this: the probe opens every process and reads command lines, and
    /// on a small VM or a locked-down office desktop that competes with the
    /// window for the few available cores. Agent badges tolerate a slower poll.
    pub process_poll: Duration,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            program: None,
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            cols: 100,
            rows: 30,
            scrollback: 10_000,
            label: String::new(),
            palette: cob_term_core::Palette::default(),
            agents: None,
            process_poll: PROCESS_POLL,
        }
    }
}
