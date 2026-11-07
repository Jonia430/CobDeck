//! Session orchestration.
//!
//! Each session owns exactly one thread that feeds a [`cob_term::Terminal`].
//! PTY/SSH output, keyboard input and window resizes all go through that
//! thread's queue. The UI receives immutable frames and never parses bytes,
//! which is what keeps fast output and live resizes coherent.

mod actor;
mod process;
mod shell;

use std::path::PathBuf;

pub use actor::{
    Feed, FeedSender, FrameSink, SearchSnapshot, SessionEvent, SessionEvents, SessionHandle,
    SessionId, SessionKind, StreamCommand, StreamPeer, spawn_local, spawn_stream,
};
/// The single POSIX quoting rule shared by shell integration scripts and the
/// remote command lines the UI builds.
pub use shell::posix_quote;

/// A bundled Starship executable and the config selected for this session.
#[derive(Clone, Debug)]
pub struct StarshipLaunch {
    pub exe: PathBuf,
    pub config: PathBuf,
    pub cache: PathBuf,
}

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
    /// The selected Starship prompt, when one was chosen.
    pub starship: Option<StarshipLaunch>,
    pub cols: u16,
    pub rows: u16,
    pub scrollback: usize,
    /// Display name in the sidebar.
    pub label: String,
    /// Colours every cell is resolved with. The UI pushes theme changes later
    /// with [`SessionHandle::set_palette`].
    pub palette: cob_term::Palette,
    /// Agent definitions already resolved from the user's settings (built-in,
    /// custom and disabled). `None` keeps the built-in defaults; the process
    /// watcher must see the same list as the UI or a custom agent is never
    /// attributed and a disabled one still is.
    pub agents: Option<Vec<cob_agent::RegistryAgent>>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            program: None,
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            starship: None,
            cols: 100,
            rows: 30,
            scrollback: 10_000,
            label: String::new(),
            palette: cob_term::Palette::default(),
            agents: None,
        }
    }
}
