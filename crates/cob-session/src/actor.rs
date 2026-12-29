//! The per-session actor. All terminal mutations happen here.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use async_channel::{Receiver, Sender};
use crossbeam_channel::{Receiver as CbReceiver, Sender as CbSender, select};
use parking_lot::Mutex;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

use cob_term_core::{
    Frame, GridRange, Modes, Palette, SearchMatch, Terminal, TerminalOutput, encode_paste,
    encode_text,
};

use cob_agent::{
    AgentRef, AgentSource, MetaChange, ProcessMatch, Screen, SessionMeta, StatusTracker,
    resolve_registry,
};

use crate::SessionConfig;
use crate::process::ProcessActivity;
#[cfg(windows)]
use crate::process_tree::ProcessTree;
use crate::shell;

pub type SessionId = u64;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionKind {
    Local,
    Ssh,
}

#[derive(Clone, Debug)]
pub enum SessionEvent {
    Exited {
        code: Option<i32>,
    },
    Error(String),
    Clipboard(String),
    Bell,
    /// The metadata mutex changed. The payload is deliberately not carried:
    /// `SessionHandle::meta()` is the single copy, so a queued event can never
    /// deliver a stale snapshot.
    Meta,
    /// A scrollback search finished. Like `Meta`, this is only a wake-up; the
    /// results live in the handle's mutex.
    Search,
}

/// Latest scrollback search results. `generation` is the terminal generation
/// the matches were computed against, so a caller can tell that output has
/// moved the grid since the search ran.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchSnapshot {
    pub query: String,
    pub generation: u64,
    pub matches: Vec<SearchMatch>,
}

/// Latest-wins frame slot plus a one-shot wake. Intermediate frames are
/// intentionally dropped: only the newest complete picture matters.
///
/// A baseline of the last published snapshot lets the actor skip a publish
/// when the new picture is identical (an OSC reply, a `\r` that repaints the
/// same cells, a DEC 2026 flush with no visual change). Without it every feed
/// would become a full-window repaint on the UI thread, which is the dominant
/// cost on a software renderer.
#[derive(Clone)]
pub struct FrameSink {
    latest: Arc<Mutex<Option<Arc<Frame>>>>,
    /// The last frame handed to the UI. Kept so an unchanged viewport can be
    /// recognised without a round trip; it shares the allocation with the
    /// UI's copy whenever the UI has taken that frame.
    baseline: Arc<Mutex<Option<Arc<Frame>>>>,
    wake: Sender<()>,
}

impl FrameSink {
    fn new() -> (Self, Receiver<()>) {
        let (wake, rx) = async_channel::bounded(1);
        (
            Self {
                latest: Arc::new(Mutex::new(None)),
                baseline: Arc::new(Mutex::new(None)),
                wake,
            },
            rx,
        )
    }

    pub fn take(&self) -> Option<Arc<Frame>> {
        self.latest.lock().take()
    }

    pub fn peek(&self) -> Option<Arc<Frame>> {
        self.latest.lock().clone()
    }

    /// Publish `frame` unless it shows the same picture as the last one.
    /// Returns whether a frame was published (and the UI woken).
    pub(crate) fn publish(&self, frame: Arc<Frame>) -> bool {
        {
            let mut baseline = self.baseline.lock();
            if baseline
                .as_ref()
                .is_some_and(|previous| previous.shows_same_picture(&frame))
            {
                return false;
            }
            *baseline = Some(frame.clone());
        }
        *self.latest.lock() = Some(frame);
        let _ = self.wake.try_send(());
        true
    }
}

/// The UI-facing handle. Dropping it terminates the session.
///
/// Every field is private: a holder may read the frame slot, the wake signal,
/// the event queue and the metadata, but cannot replace the stream, mutate the
/// session identity or steal events from another consumer. The only writer is
/// the session actor.
///
/// # Backpressure
///
/// Input and control calls ([`Self::write`], [`Self::paste`],
/// [`Self::resize`], [`Self::scroll`], …) enqueue into a bounded command queue
/// and **block while it is full**. That is deliberate: the actor is the single
/// consumer, so a full queue means it is behind, and the producing thread waits
/// instead of growing memory without limit. Input bytes are never dropped or
/// reordered. The queue is sized generously (`COMMAND_CAPACITY`, 256), and resizes
/// are coalesced by the actor, so in normal use a send returns immediately.
pub struct SessionHandle {
    id: SessionId,
    label: String,
    kind: SessionKind,
    /// Direct PTY child for local sessions; `None` for stream sessions.
    shell_pid: Option<u32>,
    frames: FrameSink,
    wake: Receiver<()>,
    events: SessionEvents,
    /// The current metadata snapshot. Readers clone the `Arc`, never the
    /// snapshot itself: the UI asks for it once per pane per frame.
    meta: Arc<Mutex<Arc<SessionMeta>>>,
    /// Newest directory a shell reported over OSC 9;9, if any. PowerShell's
    /// prompt writes it because `cd` never updates that process's cwd;
    /// cmd.exe and POSIX shells leave it `None` and use the process cwd.
    reported_cwd: Arc<Mutex<Option<PathBuf>>>,
    /// Interactive shell name learned from a remote process probe (`bash`).
    shell_name: Mutex<Option<String>>,
    search: Arc<Mutex<SearchSnapshot>>,
    /// Updated by the local process watcher or the SSH process probe. Kept
    /// separate from `SessionMeta` because activity changes every poll while
    /// the visible metadata often does not.
    process_activity: Arc<std::sync::Mutex<ProcessActivity>>,
    cmd: CbSender<Command>,
}

/// The session's lifecycle event stream.
///
/// Deliberately not `Clone`: the queue has exactly one consumer. A holder
/// borrows it from [`SessionHandle::events`] and drains it with [`Self::recv`]
/// or [`Self::try_recv`]; the owning handle keeps the queue alive.
pub struct SessionEvents(Receiver<SessionEvent>);

impl SessionEvents {
    /// Wait for the next lifecycle event.
    pub async fn recv(&self) -> Result<SessionEvent, async_channel::RecvError> {
        self.0.recv().await
    }

    /// Take an already-queued event without blocking.
    pub fn try_recv(&self) -> Result<SessionEvent, async_channel::TryRecvError> {
        self.0.try_recv()
    }
}

impl std::fmt::Debug for SessionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionHandle")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("kind", &self.kind)
            .finish()
    }
}

impl SessionHandle {
    /// Stable id assigned when the session actor started.
    pub fn id(&self) -> SessionId {
        self.id
    }

    /// Display label the session was spawned with (the initial tab title).
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Local PTY session or stream session.
    pub fn kind(&self) -> SessionKind {
        self.kind
    }

    /// Direct PTY child for local sessions; `None` for stream sessions.
    pub fn shell_pid(&self) -> Option<u32> {
        self.shell_pid
    }

    /// Latest-wins frame slot. Cloning the sink is how a view follows frames;
    /// nothing outside the actor can publish into it.
    pub fn frames(&self) -> &FrameSink {
        &self.frames
    }

    /// One wake-up per published frame. A plain channel: a lost wake is
    /// covered by the frame slot still holding the newest frame.
    pub fn wake(&self) -> &Receiver<()> {
        &self.wake
    }

    /// Lifecycle events (clipboard, meta, search, exit). Exactly one consumer
    /// should drain this; the events are notifications, not state, and the
    /// stream is not cloneable.
    pub fn events(&self) -> &SessionEvents {
        &self.events
    }

    /// Directory the local shell is currently in.
    ///
    /// The shell's own report (OSC 9;9, written by the injected PowerShell
    /// prompt) wins: PowerShell keeps a `cd` in its runspace and never updates
    /// the process cwd. cmd.exe and POSIX shells report nothing and fall back
    /// to the process cwd, which follows a manual `cd` for them. Stream (SSH)
    /// sessions have no local process cwd; their live directory is probed over
    /// the connection.
    pub fn current_dir(&self) -> Option<PathBuf> {
        self.reported_cwd
            .lock()
            .clone()
            .or_else(|| self.shell_pid.and_then(crate::process::current_dir))
    }

    /// Record a cwd learned out of band, such as the remote shell-cwd probe
    /// reusing the agent process snapshot. The actor's OSC scanner writes the
    /// same slot when a shell reports its directory itself.
    pub fn report_cwd(&self, path: PathBuf) {
        *self.reported_cwd.lock() = Some(path);
    }

    /// Record the interactive shell's executable name learned out of band.
    pub fn report_shell_name(&self, name: String) {
        *self.shell_name.lock() = Some(name);
    }

    /// Shell name reported by [`Self::report_shell_name`], if any.
    pub fn shell_name(&self) -> Option<String> {
        self.shell_name.lock().clone()
    }

    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.cmd.send(Command::Write(bytes.into()));
    }

    /// Forward a pointer report to the running program without treating it as
    /// typed input. Moving the mouse or scrolling a TUI must not make an idle
    /// agent look like it started a turn; the screen detector remains the
    /// authority for whether that interaction made the agent work.
    pub fn write_pointer(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.cmd.send(Command::WritePointer(bytes.into()));
    }

    pub fn paste(&self, text: impl Into<String>) {
        let _ = self.cmd.send(Command::Paste(text.into()));
    }

    /// Write text as if it had been typed (an IME commit, WM_CHAR input or a
    /// path inserted into the line). The actor encodes it for the terminal
    /// mode in force at that moment; press keys go through `write` instead.
    pub fn write_text(&self, text: impl Into<String>) {
        let _ = self.cmd.send(Command::WriteText(text.into()));
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.cmd.send(Command::Resize {
            cols,
            rows,
            immediate: false,
        });
    }

    /// Apply the first real layout immediately instead of waiting for the PTY
    /// settle window. Startup sessions begin with a placeholder size; a shell
    /// that formats its first command before the settled resize arrives leaves
    /// width-dependent output (PowerShell tables, for example) at the wrong
    /// width. Later resizes keep the ordinary coalescing path.
    pub fn resize_initial(&self, cols: u16, rows: u16) {
        let _ = self.cmd.send(Command::Resize {
            cols,
            rows,
            immediate: true,
        });
    }

    /// Hold PTY size syncs (a splitter drag is active). Releasing the hold
    /// flushes a pending settled size immediately.
    pub fn hold_pty(&self, held: bool) {
        let _ = self.cmd.send(Command::HoldPty(held));
    }

    /// Hold grid reflow while a splitter is being dragged. Resizes still enter
    /// the ordered command queue, but only the newest size is applied when the
    /// hold is released. Like the PTY hold, it also releases itself after a
    /// period without a new resize.
    pub fn hold_resize(&self, held: bool) {
        let _ = self.cmd.send(Command::HoldResize(held));
    }

    /// Tell the emulator how big one painted cell is. Programs use it for
    /// CSI 14 t / 16 t replies (text-area pixel size and cell size).
    pub fn set_cell_size(&self, width: u16, height: u16) {
        let _ = self.cmd.send(Command::SetCellSize { width, height });
    }

    pub fn scroll(&self, delta: i32) {
        let _ = self.cmd.send(Command::Scroll(delta));
    }

    pub fn scroll_to_bottom(&self) {
        let _ = self.cmd.send(Command::ScrollToBottom);
    }

    /// Scroll to an absolute display offset (`0` = live screen). The
    /// scrollbar thumb and track jumps use this instead of a delta so a slow
    /// frame update cannot accumulate drift.
    pub fn scroll_to(&self, offset: usize) {
        let _ = self.cmd.send(Command::ScrollTo(offset));
    }

    pub fn focus(&self, focused: bool) {
        let _ = self.cmd.send(Command::Focus(focused));
    }

    pub fn kill(&self) {
        let _ = self.cmd.send(Command::Kill);
    }

    /// Recolour every cell the terminal draws. `cob-term-core` resolves colours
    /// while building a frame, so the actor must be told when the theme
    /// changes; the UI never repaints cells itself.
    pub fn set_palette(&self, palette: Palette) {
        let _ = self.cmd.send(Command::SetPalette(palette));
    }

    /// Enable or disable the per-line wall-clock metadata carried by frames.
    /// The setting is presentation-only and never changes terminal bytes.
    pub fn set_line_timestamps(&self, enabled: bool) {
        let _ = self.cmd.send(Command::SetLineTimestamps(enabled));
    }

    /// Raise or lower the minimum gap between published frames. The UI uses a
    /// longer interval when GPUI selected a software rasterizer; frames stay
    /// latest-wins, so only intermediate pictures are dropped, never bytes.
    pub fn set_frame_interval(&self, interval: Duration) {
        let _ = self.cmd.send(Command::SetFrameInterval(interval));
    }

    /// Tell the actor whether this pane is on screen. See [`Command::SetVisible`].
    pub fn set_visible(&self, visible: bool) {
        let _ = self.cmd.send(Command::SetVisible(visible));
    }

    pub fn meta(&self) -> Arc<SessionMeta> {
        self.meta.lock().clone()
    }

    /// Last observed process activity for this pane.
    pub fn process_activity(&self) -> ProcessActivity {
        *self
            .process_activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Refresh a local pane's process tree. Stream sessions (SSH) have no
    /// local process tree and return the last remote probe result.
    pub fn refresh_process_activity(&self) -> ProcessActivity {
        if let Some(shell_pid) = self.shell_pid
            && let Some(activity) = crate::process::inspect_activity(shell_pid)
        {
            *self
                .process_activity
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = activity;
        }
        self.process_activity()
    }

    /// Publish a process observation made outside the actor (the SSH probe).
    pub fn observe_process_activity(&self, activity: ProcessActivity) {
        *self
            .process_activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = activity;
    }

    /// Search the scrollback and the live screen on the session thread. The
    /// results arrive through [`SessionEvent::Search`]; this never blocks the
    /// caller and never touches terminal state directly.
    pub fn search(&self, query: impl Into<String>, limit: usize) {
        let _ = self.cmd.send(Command::Search {
            query: query.into(),
            limit,
            reply: None,
        });
    }

    /// Copy the text in a scrollback-stable cell range to the clipboard.
    ///
    /// The actor formats the range from the authoritative grid, including
    /// history rows outside the UI's current frame, and publishes the result
    /// through [`SessionEvent::Clipboard`]. Empty ranges leave the clipboard
    /// untouched.
    pub fn copy_range(&self, range: GridRange) {
        let _ = self.cmd.send(Command::CopyRange(range, None));
    }

    /// Server-side queries use a private reply slot. Two attached clients
    /// must never consume each other's selection or search results.
    pub fn query_search(&self, query: String, limit: usize) -> Option<SearchSnapshot> {
        self.query(|reply| Command::Search {
            query,
            limit,
            reply: Some(reply),
        })
    }

    pub fn query_range(&self, range: GridRange) -> Option<Option<String>> {
        self.query(|reply| Command::CopyRange(range, Some(reply)))
    }

    fn query<T>(&self, build: impl FnOnce(CbSender<T>) -> Command) -> Option<T> {
        let (reply, rx) = crossbeam_channel::bounded(1);
        let deadline = Instant::now() + Duration::from_secs(5);
        self.cmd.send_deadline(build(reply), deadline).ok()?;
        rx.recv_deadline(deadline).ok()
    }

    /// Results of the last [`Self::search`] call. `generation` tells the caller
    /// whether output has changed the grid since.
    pub fn search_results(&self) -> SearchSnapshot {
        self.search.lock().clone()
    }

    pub fn set_agent(&self, agent: Option<AgentRef>) {
        let _ = self.cmd.send(Command::SetAgent {
            agent,
            source: None,
        });
    }

    /// Apply an agent attributed outside the actor (the SSH process probe).
    /// `None` reports a positive "no agent in the process tree" result and
    /// clears the process-confirmed agent. See `Actor::observe_no_agent`.
    pub fn set_agent_from_process(&self, agent: Option<AgentRef>) {
        let _ = self.cmd.send(Command::SetAgent {
            agent,
            source: Some(AgentSource::Process),
        });
    }

    /// The pane is on screen: drop the "finished, results ready" latch.
    /// Cheap to call every frame; the actor only publishes when it changes.
    pub fn mark_seen(&self) {
        let _ = self.cmd.send(Command::MarkSeen);
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        // Never block the dropping thread: `try_send` is enough because
        // dropping `cmd` right afterwards closes the channel, and the actor
        // treats a disconnected command queue as "killed" (`Actor::run` tail).
        let _ = self.cmd.try_send(Command::Kill);
    }
}

pub(crate) enum Command {
    Write(Vec<u8>),
    /// Pointer reports are byte-for-byte user input to the program, but they
    /// do not start an agent turn on their own.
    WritePointer(Vec<u8>),
    /// Typed text, encoded by the actor for the current terminal modes
    /// (Win32 input mode changes how non-ASCII characters must be sent).
    WriteText(String),
    Paste(String),
    Resize {
        cols: u16,
        rows: u16,
        /// The first real layout after session startup is forwarded to the
        /// program without the settle delay. Interactive resizes stay
        /// coalesced and wait for a stable size.
        immediate: bool,
    },
    /// The grid keeps resizing freely; only the PTY size sync is paused
    /// (splitter drag). Releasing the hold flushes a pending settled size.
    HoldPty(bool),
    /// Coalesce grid reflows while the splitter moves. Releasing applies only
    /// the newest pending size.
    HoldResize(bool),
    /// Painted cell metrics, used to answer CSI 14/16 size queries.
    SetCellSize {
        width: u16,
        height: u16,
    },
    Scroll(i32),
    ScrollToBottom,
    ScrollTo(usize),
    /// Case-insensitive search over scrollback and the live screen.
    Search {
        query: String,
        limit: usize,
        reply: Option<CbSender<SearchSnapshot>>,
    },
    /// Format a scrollback-stable cell range as plain text for the clipboard.
    CopyRange(GridRange, Option<CbSender<Option<String>>>),
    Focus(bool),
    SetAgent {
        agent: Option<AgentRef>,
        source: Option<AgentSource>,
    },
    /// Clear the finished-turn latch; the user has seen this pane.
    MarkSeen,
    /// Replace the terminal palette (theme switch).
    SetPalette(Palette),
    /// Include wall-clock timestamps for visible terminal lines.
    SetLineTimestamps(bool),
    /// Minimum gap between published frames. The UI raises this on a software
    /// renderer: a full-window redraw cannot keep up with 125 frames per
    /// second, and building a viewport snapshot for every dropped frame is
    /// wasted CPU. Bytes are never dropped by this, only intermediate frames.
    SetFrameInterval(Duration),
    /// The pane is (or is no longer) on screen.
    ///
    /// A hidden pane keeps parsing output and accumulating its dirty flag but
    /// stops building viewport snapshots: a background tab or a stashed
    /// workspace would otherwise build a full frame per interval for a picture
    /// nobody paints. Becoming visible publishes the current screen at once, so
    /// a tab switch never shows the frame that was current when it was hidden.
    SetVisible(bool),
    Kill,
}

/// Bytes and lifecycle events from a transport (local PTY reader or SSH), plus
/// agent attribution from the local process watcher.
#[derive(Debug)]
pub enum Feed {
    Bytes(Vec<u8>),
    Eof,
    Exit(Option<i32>),
    Error(String),
    /// `None` means the shell's process tree no longer contains an agent.
    Agent(Option<ProcessMatch>),
}

/// Commands the session actor sends to an SSH transport task.
#[derive(Debug)]
pub enum StreamCommand {
    Write(Vec<u8>),
    Resize(u16, u16),
    Close,
}

/// The transport side of a stream session (SSH today).
pub struct StreamPeer {
    feed: CbSender<Feed>,
    /// Bounded: the actor blocks when the transport falls behind instead of
    /// buffering user input without limit. See `STREAM_COMMAND_CAPACITY`.
    pub commands: tokio::sync::mpsc::Receiver<StreamCommand>,
}

/// A cloneable handle an async transport uses to enqueue feed messages. When
/// the bounded queue is full it awaits instead of blocking, so backpressure
/// never stalls a runtime worker thread.
#[derive(Clone)]
pub struct FeedSender(CbSender<Feed>);

impl FeedSender {
    pub async fn send(&self, mut message: Feed) {
        loop {
            match self.0.try_send(message) {
                Ok(()) => return,
                Err(crossbeam_channel::TrySendError::Full(returned)) => {
                    message = returned;
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Err(crossbeam_channel::TrySendError::Disconnected(_)) => return,
            }
        }
    }
}

impl StreamPeer {
    /// A handle for the async channel task. Keeping it separate from the peer
    /// lets the task await backpressure while still owning `commands`.
    pub fn feed_handle(&self) -> FeedSender {
        FeedSender(self.feed.clone())
    }

    pub fn output(&self, bytes: &[u8]) {
        let _ = self.feed.send(Feed::Bytes(bytes.to_vec()));
    }

    pub fn exit(&self, code: Option<i32>) {
        let _ = self.feed.send(Feed::Exit(code));
    }

    /// Signal that the output side is closed. Sent after the final bytes so
    /// the actor can finish a pending exit without losing the tail.
    pub fn eof(&self) {
        let _ = self.feed.send(Feed::Eof);
    }

    pub fn error(&self, message: impl Into<String>) {
        let _ = self.feed.send(Feed::Error(message.into()));
    }
}

trait Backend: Send {
    fn write(&mut self, bytes: &[u8]) -> anyhow::Result<()>;
    fn paste(&mut self, text: &str, modes: Modes) -> anyhow::Result<()> {
        self.write(&encode_paste(text, modes))
    }
    fn resize(&mut self, cols: u16, rows: u16) -> anyhow::Result<()>;
    fn close(&mut self);
}

struct LocalBackend {
    writer: Box<dyn Write + Send>,
    master: Box<dyn MasterPty + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    #[cfg(windows)]
    shell_pid: Option<u32>,
    #[cfg(windows)]
    process_tree: Option<ProcessTree>,
}

impl Backend for LocalBackend {
    fn write(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()?;
        Ok(())
    }

    fn paste(&mut self, text: &str, modes: Modes) -> anyhow::Result<()> {
        #[cfg(windows)]
        if modes.win32_input
            && text.len() >= crate::console_input::MIN_DIRECT_PASTE_BYTES
            && let Some(pid) = self.shell_pid
        {
            match crate::console_input::try_paste(pid, text) {
                Ok(true) => {
                    log::debug!(
                        "direct console paste for session {pid}: {} bytes enqueued in one burst",
                        text.len()
                    );
                    return Ok(());
                }
                Ok(false) => {}
                Err(error) => {
                    log::debug!(
                        "direct console paste unavailable for session {pid}: {error}; \
                         falling back to the PTY"
                    );
                }
            }
        }
        self.write(&encode_paste(text, modes))
    }

    fn resize(&mut self, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| anyhow::anyhow!("pty resize: {error}"))
    }

    fn close(&mut self) {
        #[cfg(windows)]
        if let Some(process_tree) = &self.process_tree {
            match process_tree.terminate() {
                Ok(()) => return,
                Err(error) => log::warn!(
                    "failed to terminate the terminal process job: {error}; falling back to the \
                     process tree"
                ),
            }
        }
        #[cfg(windows)]
        if let Some(shell_pid) = self.shell_pid {
            crate::process::terminate_tree(shell_pid);
        }
        let _ = self.killer.kill();
    }
}

struct StreamBackend {
    commands: tokio::sync::mpsc::Sender<StreamCommand>,
}

impl Backend for StreamBackend {
    fn write(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        // The actor thread is a plain OS thread, so `blocking_send` is valid
        // here: when the transport is behind, the actor waits (and with it the
        // bounded command queue) instead of buffering input without limit.
        self.commands
            .blocking_send(StreamCommand::Write(bytes.to_vec()))
            .map_err(|_| anyhow::anyhow!("ssh transport is closed"))
    }

    fn resize(&mut self, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.commands
            .blocking_send(StreamCommand::Resize(cols, rows))
            .map_err(|_| anyhow::anyhow!("ssh transport is closed"))
    }

    fn close(&mut self) {
        // The actor drops this sender when it exits, which closes the receiver
        // and ends the transport task; a dropped `Close` only skips the eager
        // channel close, so this must not block.
        let _ = self.commands.try_send(StreamCommand::Close);
    }
}

pub fn spawn_local(config: SessionConfig) -> anyhow::Result<SessionHandle> {
    let mut spec = shell::resolve(config.program.as_deref(), &config.args, &config.label);
    spec = shell::with_readline(spec);
    let rows = config.rows.max(1);
    let cols = config.cols.max(2);

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|error| anyhow::anyhow!("openpty failed: {error}"))?;

    let mut command = CommandBuilder::new(&spec.program);
    for arg in &spec.args {
        command.arg(arg);
    }
    if let Some(cwd) = &config.cwd {
        command.cwd(cwd);
    }
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    command.env("TERM_PROGRAM", cob_brand::NAME);
    command.env("TERM_PROGRAM_VERSION", cob_brand::VERSION);
    for (key, value) in &config.env {
        command.env(key, value);
    }
    for (key, value) in &spec.env {
        command.env(key, value);
    }

    let child = pair
        .slave
        .spawn_command(command)
        .map_err(|error| anyhow::anyhow!("failed to start {:?}: {error}", spec.program))?;
    let shell_pid = child.process_id();
    drop(pair.slave);

    #[cfg(windows)]
    let process_tree = shell_pid.and_then(|pid| match ProcessTree::attach(pid) {
        Ok(process_tree) => Some(process_tree),
        Err(error) => {
            log::warn!("local session {pid} is not owned by a process job: {error:#}");
            None
        }
    });

    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|error| anyhow::anyhow!("pty reader: {error}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|error| anyhow::anyhow!("pty writer: {error}"))?;
    let master = pair.master;
    let killer = child.clone_killer();

    let (feed_tx, feed_rx) = crossbeam_channel::bounded(FEED_CAPACITY);
    let (reader_done_tx, reader_done_rx) = crossbeam_channel::bounded(1);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    spawn_reader(id, reader, feed_tx.clone(), reader_done_tx);
    spawn_waiter(id, child, feed_tx.clone(), reader_done_rx);

    // The registry comes from the caller's settings; resolving an empty one
    // here used to drop custom agents and re-enable disabled ones.
    let registry = config
        .agents
        .clone()
        .unwrap_or_else(|| resolve_registry(&[], &[]));
    let backend: Box<dyn Backend> = Box::new(LocalBackend {
        writer,
        master,
        killer,
        #[cfg(windows)]
        shell_pid,
        #[cfg(windows)]
        process_tree,
    });
    let handle = spawn_actor(
        ActorConfig {
            cols,
            rows,
            scrollback: config.scrollback,
            label: spec.label,
            kind: SessionKind::Local,
            shell_pid,
            palette: config.palette,
            // Windows' console host paints PowerShell's line editor with the
            // console's legacy "grey on black" default attribute, which an
            // older host reports as an explicit ANSI black background. Paint it
            // as the terminal background instead of a visible band.
            black_background_is_default: cfg!(windows) && shell::is_powershell(&spec.program),
        },
        backend,
        feed_rx,
    )?;
    if let Some(shell_pid) = shell_pid {
        crate::process::spawn_watcher(
            id,
            shell_pid,
            registry,
            feed_tx,
            config.process_poll,
            handle.process_activity.clone(),
        );
    }
    Ok(handle)
}

/// Start a session whose bytes come from an external transport (SSH).
///
/// The caller drives the returned [`StreamPeer`]: write server output with
/// [`StreamPeer::output`], report the exit with [`StreamPeer::exit`], and read
/// user input/resize commands from `peer.commands`.
pub fn spawn_stream(
    cols: u16,
    rows: u16,
    scrollback: usize,
    label: String,
) -> anyhow::Result<(SessionHandle, StreamPeer)> {
    let (command_tx, command_rx) = tokio::sync::mpsc::channel(STREAM_COMMAND_CAPACITY);
    let (feed_tx, feed_rx) = crossbeam_channel::bounded(FEED_CAPACITY);
    let backend: Box<dyn Backend> = Box::new(StreamBackend {
        commands: command_tx,
    });
    let handle = spawn_actor(
        ActorConfig {
            cols: cols.max(2),
            rows: rows.max(1),
            scrollback,
            label,
            kind: SessionKind::Ssh,
            shell_pid: None,
            // Stream sessions start with the built-in palette; the UI pushes
            // the active theme with `SessionHandle::set_palette`.
            palette: Palette::default(),
            // A remote shell writes its own colours; only a Windows console
            // host reports defaults as ANSI black.
            black_background_is_default: false,
        },
        backend,
        feed_rx,
    )?;
    Ok((
        handle,
        StreamPeer {
            feed: feed_tx,
            commands: command_rx,
        },
    ))
}

/// State wiring for a projection session. The handle's side is the ordinary
/// [`SessionHandle`]; the peer's side is the [`crate::ProjectionPeer`], which
/// receives `commands` (bridged from the handle's command queue) and owns the
/// shared slots it injects authoritative frames, metadata, search results and
/// events into.
pub(crate) struct ProjectionWiring {
    pub(crate) commands: CbReceiver<Command>,
    pub(crate) frames: FrameSink,
    pub(crate) meta: Arc<Mutex<Arc<SessionMeta>>>,
    pub(crate) search: Arc<Mutex<SearchSnapshot>>,
    pub(crate) events: Sender<SessionEvent>,
}

/// Build the handle and wiring for a projection session without creating a
/// terminal, PTY, or any actor/reader/watcher thread.
pub(crate) fn projection_handle(label: String) -> (SessionHandle, ProjectionWiring) {
    let (cmd_tx, cmd_rx) = crossbeam_channel::bounded(COMMAND_CAPACITY);
    let (events_tx, events_rx) = async_channel::unbounded();
    let (frames, wake) = FrameSink::new();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let tracker = StatusTracker::new(label.clone(), 0);
    let meta = Arc::new(Mutex::new(Arc::new(tracker.snapshot())));
    let search = Arc::new(Mutex::new(SearchSnapshot::default()));
    let handle = SessionHandle {
        id,
        label,
        kind: SessionKind::Ssh,
        shell_pid: None,
        frames: frames.clone(),
        wake,
        events: SessionEvents(events_rx),
        meta: meta.clone(),
        reported_cwd: Arc::new(Mutex::new(None)),
        shell_name: Mutex::new(None),
        search: search.clone(),
        process_activity: Arc::new(std::sync::Mutex::new(ProcessActivity::default())),
        cmd: cmd_tx,
    };
    let wiring = ProjectionWiring {
        commands: cmd_rx,
        frames,
        meta,
        search,
        events: events_tx,
    };
    (handle, wiring)
}

struct ActorConfig {
    cols: u16,
    rows: u16,
    scrollback: usize,
    label: String,
    kind: SessionKind,
    shell_pid: Option<u32>,
    palette: Palette,
    /// The pane's shell draws its command line through the Windows console's
    /// legacy attributes, so an explicit ANSI black background from it means the
    /// console default. See
    /// [`cob_term_core::TerminalOptions::black_background_is_default`].
    black_background_is_default: bool,
}

fn spawn_actor(
    config: ActorConfig,
    backend: Box<dyn Backend>,
    feed_rx: CbReceiver<Feed>,
) -> anyhow::Result<SessionHandle> {
    let (cmd_tx, cmd_rx) = crossbeam_channel::bounded(COMMAND_CAPACITY);
    let (events_tx, events_rx) = async_channel::unbounded();
    let (frames, wake) = FrameSink::new();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);

    let ActorConfig {
        cols,
        rows,
        scrollback,
        label,
        kind,
        shell_pid,
        palette,
        black_background_is_default,
    } = config;
    let tracker = StatusTracker::new(label.clone(), 0);
    let started = tracker.started_at();
    let meta = Arc::new(Mutex::new(Arc::new(tracker.snapshot())));
    let reported_cwd = Arc::new(Mutex::new(None));
    let search = Arc::new(Mutex::new(SearchSnapshot::default()));

    let thread_frames = frames.clone();
    let thread_meta = meta.clone();
    let thread_reported_cwd = reported_cwd.clone();
    let thread_search = search.clone();
    thread::Builder::new()
        .name(format!("{}-session-{id}", cob_brand::SLUG))
        .spawn(move || {
            // The terminal must be created on the thread that owns it: the
            // libghostty-vt backend's handles are not `Send`, and the actor is
            // its only writer.
            //
            // Windows ConPTY must not pull scrollback when the viewport grows:
            // the host repaints into the taller grid instead, and pulling
            // replays history. Unix PTYs and SSH keep the pull.
            let options = cob_term_core::TerminalOptions {
                resize_pull_scrollback: !(cfg!(windows) && kind == SessionKind::Local),
                black_background_is_default,
            };
            let mut terminal = Terminal::new_with_options(cols, rows, scrollback, options);
            terminal.set_palette(palette);
            let mut actor = Actor {
                id,
                terminal,
                frames: thread_frames,
                line_timestamps: LineTimestamps::default(),
                events: events_tx,
                backend,
                dirty: true,
                exited: false,
                visible: true,
                last_publish: Instant::now() - Duration::from_secs(1),
                frame_interval: DEFAULT_FRAME_INTERVAL,
                tracker,
                screen: Screen {
                    title: String::new(),
                    lines: Vec::new(),
                },
                meta: thread_meta,
                reported_cwd: thread_reported_cwd,
                cwd_osc: crate::osc::CwdOsc::default(),
                search: thread_search,
                started,
                last_meta: Instant::now() - Duration::from_secs(1),
                last_screen: Instant::now() - Duration::from_secs(1),
                last_screen_generation: 0,
                cached_terminal_palette: None,
                pending_exit: None,
                output_closed: false,
                pending_resize: None,
                pending_sync: false,
                last_apply: Instant::now(),
                last_synced: (cols.max(2), rows.max(1)),
                resize_hold: false,
                resize_hold_since: Instant::now(),
                pty_hold: false,
                pty_hold_since: Instant::now(),
            };
            actor.publish_now();
            actor.run(cmd_rx, feed_rx);
        })
        .map_err(|error| anyhow::anyhow!("failed to start session thread: {error}"))?;

    Ok(SessionHandle {
        id,
        label,
        kind,
        shell_pid,
        frames,
        wake,
        events: SessionEvents(events_rx),
        meta,
        reported_cwd,
        shell_name: Mutex::new(None),
        search,
        process_activity: Arc::new(std::sync::Mutex::new(ProcessActivity::default())),
        cmd: cmd_tx,
    })
}

fn spawn_reader(
    id: SessionId,
    mut reader: Box<dyn Read + Send>,
    feed: CbSender<Feed>,
    done: CbSender<()>,
) {
    let thread_feed = feed.clone();
    let spawned = thread::Builder::new()
        .name(format!("{}-reader-{id}", cob_brand::SLUG))
        .spawn(move || {
            let mut buffer = [0u8; 64 * 1024];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        if feed.send(Feed::Bytes(buffer[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                    Err(error) => {
                        // A read failure is not a clean end of stream: report it
                        // so the pane stops instead of silently going quiet.
                        let _ = feed.send(Feed::Error(format!("pty read failed: {error}")));
                        let _ = done.send(());
                        return;
                    }
                }
            }
            let _ = feed.send(Feed::Eof);
            let _ = done.send(());
        });
    if let Err(error) = spawned {
        let _ = thread_feed.send(Feed::Error(format!(
            "failed to start the pty reader: {error}"
        )));
    }
}

/// How long the waiter lets the reader drain the PTY after the child exits.
/// Unix PTYs reach EOF as soon as the slave side closes; the timeout only
/// guards against a descendant that keeps the terminal open. Windows ConPTY
/// keeps its output pipe open until the master is dropped, so it must not
/// wait here.
#[cfg(not(windows))]
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

fn spawn_waiter(
    id: SessionId,
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
    feed: CbSender<Feed>,
    reader_done: CbReceiver<()>,
) {
    let thread_feed = feed.clone();
    let spawned = thread::Builder::new()
        .name(format!("{}-wait-{id}", cob_brand::SLUG))
        .spawn(move || {
            let code = child.wait().ok().map(|status| status.exit_code() as i32);
            // A fast-exiting child (`sh -c "echo hi"`) can be reaped before
            // the reader thread is scheduled. On Unix, publish every byte
            // and Eof before Exit, otherwise the actor stops on Exit and the
            // command's final output is discarded. ConPTY cannot report EOF
            // before the master drops, so Windows keeps the old ordering.
            #[cfg(not(windows))]
            {
                let _ = reader_done.recv_timeout(DRAIN_TIMEOUT);
            }
            #[cfg(windows)]
            {
                drop(reader_done);
            }
            let _ = feed.send(Feed::Exit(code));
        });
    if let Err(error) = spawned {
        // Without this wait thread the pane would never publish an exit.
        let _ = thread_feed.send(Feed::Error(format!(
            "failed to start the child waiter: {error}"
        )));
    }
}

/// Floor and ceiling for the viewport poll handed to the agent detector.
///
/// The poll scales with the frame interval: a software-rendered window already
/// runs at 33 ms frames, and reading the whole viewport ten times a second
/// while the UI is that slow only competes with it. Blocked/idle prompts are
/// still noticed within a couple of frames at 33 ms × 6 ≈ 200 ms.
const SCREEN_POLL_MIN: Duration = Duration::from_millis(100);
const SCREEN_POLL_MAX: Duration = Duration::from_millis(250);

fn screen_poll_for(frame_interval: Duration) -> Duration {
    (frame_interval * 6).clamp(SCREEN_POLL_MIN, SCREEN_POLL_MAX)
}

/// Bounded queue between the transport (PTY reader thread or SSH task) and the
/// actor. Chunks are at most 64 KiB, so this caps buffered output at 8 MiB; a
/// full queue blocks the reader, which is what makes the backpressure contract
/// real. An unbounded queue grew without limit whenever the actor fell behind.
const FEED_CAPACITY: usize = 128;

/// Bounded queue between the UI and the actor for input and control commands.
///
/// It is deliberately generous: a keystroke burst, a wheel burst and a resize
/// drag all enqueue small messages. When the actor is behind, [`SessionHandle`]
/// senders block (backpressure) rather than growing the queue without limit;
/// a bounded queue makes "the actor is the single consumer" a real contract.
/// The local variant is a `crossbeam_channel`, the stream variant a bounded
/// `tokio` channel with the same reasoning.
pub(crate) const COMMAND_CAPACITY: usize = 256;

/// Bounded queue between the actor and a stream transport (SSH). The actor
/// blocks in `blocking_send` when the transport is behind, which propagates
/// backpressure to the UI through [`COMMAND_CAPACITY`].
const STREAM_COMMAND_CAPACITY: usize = 256;

/// Outside a split drag, the grid follows the pane immediately and the PTY is
/// told about the size after it has stayed unchanged for this long. Releasing
/// `HoldResize(false)` applies the final grid size and `HoldPty(false)` flushes
/// it immediately. See docs/RESIZE.md "Split hold / Grid & PTY settled".
const PTY_SYNC_SETTLE: Duration = Duration::from_millis(150);

/// The PTY is never told a width below this, no matter how narrow the pane:
/// a TUI asked to re-render at 2 columns poisons the scrollback with garbage
/// that no reflow can join back.
const PTY_MIN_COLS: u16 = 20;

/// `HoldResize(true)` and `HoldPty(true)` pause grid and transport resizes
/// during a splitter drag. Each hold releases on its own after this long
/// without a new resize, so a lost mouse-up cannot leave the terminal size
/// stale forever; a drag that keeps moving refreshes the deadline.
const HOLD_TIMEOUT: Duration = Duration::from_secs(2);

/// Default gap between published frames and the initial actor tick. A
/// software-rendered UI raises both with `Command::SetFrameInterval`; the tick
/// timer is rebuilt when it changes.
const DEFAULT_FRAME_INTERVAL: Duration = Duration::from_millis(8);

fn clamp_frame_interval(interval: Duration) -> Duration {
    interval.clamp(Duration::from_millis(4), Duration::from_millis(250))
}

/// Timestamp metadata keyed by the terminal's stable absolute line index.
///
/// The durable terminal state remains the single authority for cells. This
/// tracker shows the latest output time on the active physical line, then
/// freezes it when the cursor moves below that line. It is disabled unless the
/// user asks the pane to show timestamps.
const MAX_TIMESTAMP_ROWS: usize = 20_000;

#[derive(Debug, Default)]
struct LineTimestamps {
    enabled: bool,
    base: usize,
    observed_total: usize,
    times: VecDeque<Option<SystemTime>>,
    signatures: VecDeque<Option<u64>>,
    completed: VecDeque<bool>,
}

impl LineTimestamps {
    fn set_enabled(&mut self, enabled: bool, total: usize) {
        self.enabled = enabled;
        self.times.clear();
        self.signatures.clear();
        self.completed.clear();
        self.base = total.saturating_sub(MAX_TIMESTAMP_ROWS);
        self.observed_total = total;
        if enabled {
            self.times.resize(total - self.base, None);
            self.signatures.resize(total - self.base, None);
            self.completed.resize(total - self.base, false);
        }
    }

    /// Close the previously open line and any physical lines created earlier
    /// in this output chunk. The final new line stays open until the cursor
    /// moves below it. This catches lines that scroll through faster than the
    /// UI can publish frames.
    fn advance_total(&mut self, total: usize, now: SystemTime) {
        if !self.enabled {
            return;
        }
        if total < self.observed_total || self.times.is_empty() {
            self.set_enabled(true, total);
            return;
        }
        if total == self.observed_total {
            return;
        }
        // Any line known to contain content before a growth event is now
        // above the current cursor and therefore complete.
        for (index, time) in self.times.iter_mut().enumerate() {
            if !self.completed[index] && self.signatures[index].is_some() {
                *time = Some(now);
                self.completed[index] = true;
            }
        }

        let old_total = self.observed_total;
        for absolute in old_total..total {
            self.times.push_back(Some(now));
            self.signatures.push_back(None);
            self.completed.push_back(absolute + 1 < total);
        }
        self.observed_total = total;
        self.trim();
    }

    /// Return one timestamp slot per visible row. The active row carries its
    /// latest output time and is refreshed while output continues. Once the
    /// cursor moves below it, that completion time is frozen.
    fn stamp_frame(&mut self, frame: &Frame, now: SystemTime) -> Vec<Option<SystemTime>> {
        if !self.enabled {
            return Vec::new();
        }
        self.advance_total(frame.history_size + frame.rows as usize, now);
        let mut row_times = vec![None; frame.rows as usize];
        let live_cursor = frame.history_size.saturating_add(frame.cursor.row as usize);
        for row in 0..frame.rows as usize {
            let absolute =
                frame.history_size as isize + row as isize - frame.display_offset as isize;
            if absolute < 0 {
                continue;
            }
            let absolute = absolute as usize;
            let Some(index) = absolute.checked_sub(self.base) else {
                continue;
            };
            if index >= self.times.len() {
                continue;
            }

            if frame.blank_from(row, 0) {
                self.times[index] = None;
                self.signatures[index] = None;
                self.completed[index] = false;
                continue;
            }

            let signature = row_signature(frame, row);
            if self.signatures[index].is_none() {
                self.signatures[index] = Some(signature);
            }
            if absolute == live_cursor {
                self.times[index] = Some(now);
                self.completed[index] = false;
            } else if !self.completed[index] {
                self.times[index] = Some(now);
                self.completed[index] = true;
            }
            row_times[row] = self.times[index];
        }
        row_times
    }

    fn trim(&mut self) {
        while self.times.len() > MAX_TIMESTAMP_ROWS {
            self.times.pop_front();
            self.signatures.pop_front();
            self.completed.pop_front();
            self.base += 1;
        }
    }
}

fn row_signature(frame: &Frame, row: usize) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for col in 0..frame.cols as usize {
        let Some(cell) = frame.cell(row, col) else {
            break;
        };
        if cell.spacer {
            continue;
        }
        hash ^= cell.ch as u32 as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        for ch in cell.zero.iter() {
            hash ^= *ch as u32 as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

struct Actor {
    id: SessionId,
    terminal: Terminal,
    frames: FrameSink,
    /// Wall-clock line metadata for the visible timestamp gutter.
    line_timestamps: LineTimestamps,
    events: Sender<SessionEvent>,
    backend: Box<dyn Backend>,
    dirty: bool,
    exited: bool,
    last_publish: Instant,
    /// Minimum gap between published frames. The default matches the actor
    /// tick; a software-rendered UI raises it via `Command::SetFrameInterval`.
    frame_interval: Duration,
    /// Whether the pane is on screen. A hidden pane stops publishing frames.
    visible: bool,
    tracker: StatusTracker,
    /// Reused viewport buffer for the agent detector: the poll runs on the
    /// actor thread every few frames and must not allocate per row each time.
    screen: Screen,
    meta: Arc<Mutex<Arc<SessionMeta>>>,
    /// Newest cwd a shell reported over OSC 9;9; read by
    /// [`SessionHandle::current_dir`].
    reported_cwd: Arc<Mutex<Option<PathBuf>>>,
    /// Incremental scanner for the cwd sequence, fed the same bytes as the
    /// grid (PowerShell's prompt writes it; see `crate::osc`).
    cwd_osc: crate::osc::CwdOsc,
    search: Arc<Mutex<SearchSnapshot>>,
    started: Instant,
    last_meta: Instant,
    /// Last time the live screen was handed to the agent detector.
    last_screen: Instant,
    /// Terminal generation the last screen observation was built from. The
    /// detector only reads the viewport when the screen actually changed.
    last_screen_generation: u64,
    /// Palette an agent TUI cached when it started. Codex, Claude Code and
    /// other agents emit their resolved theme as fixed colours and do not all
    /// opt into live scheme notifications. Keep it even for programs that opt
    /// into DEC 2031: they can repaint the live screen, but lines already in
    /// scrollback cannot be rewritten.
    cached_terminal_palette: Option<Palette>,
    /// Exit reported by the waiter while the reader may still be delivering
    /// the tail of the output. Finishing immediately drops those bytes, so the
    /// code is held until `Feed::Eof` (or a short timeout).
    pending_exit: Option<(Option<i32>, Instant)>,
    /// The output side already reached EOF. The reader and the waiter race on
    /// normal exit, so an exit that arrives after this finishes immediately.
    output_closed: bool,
    /// Newest grid resize waiting to be applied on the next tick. Later
    /// commands overwrite earlier ones, so a drag coalesces to one reflow per
    /// tick instead of one per frame.
    pending_resize: Option<(u16, u16)>,
    /// The grid changed since the PTY was last told a size; the next settled
    /// moment (PTY_SYNC_SETTLE after the last apply, or a released hold)
    /// forwards it via [`Actor::flush_pty_sync`].
    pending_sync: bool,
    /// When the grid last changed size; the settle window starts here.
    last_apply: Instant,
    /// Last size actually sent to the backend.
    last_synced: (u16, u16),
    /// A splitter drag is active: keep the PTY on the previous settled size so
    /// the program never re-renders at intermediate widths.
    pty_hold: bool,
    pty_hold_since: Instant,
    /// A splitter drag is active: keep the rendered grid at the previous size
    /// until the pointer is released.
    resize_hold: bool,
    resize_hold_since: Instant,
}

/// How long to wait for `Feed::Eof` after an exit was reported. The waiter and
/// the reader are separate threads (or SSH events), so a transport that never
/// sends Eof must not leave the pane running forever.
const EXIT_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

impl Actor {
    fn run(mut self, cmd_rx: CbReceiver<Command>, feed_rx: CbReceiver<Feed>) {
        // The tick follows the frame interval: a software-rendered window
        // publishes at 33 ms, and a 125 Hz wake-up per pane only competes with
        // the rasterizer. `SetFrameInterval` can change it, so the timer is
        // rebuilt after that command.
        let mut tick_interval = self.frame_interval;
        let mut tick = crossbeam_channel::tick(tick_interval);
        loop {
            let mut retune = false;
            select! {
                recv(cmd_rx) -> message => match message {
                    Ok(command) => {
                        if !self.handle_command(command, &feed_rx) {
                            break;
                        }
                        retune = self.frame_interval != tick_interval;
                    }
                    Err(_) => break,
                },
                recv(feed_rx) -> message => match message {
                    Ok(feed) => {
                        if !self.handle_feed(feed) {
                            break;
                        }
                    }
                    Err(_) => break,
                },
                recv(tick) -> _ => {
                    // A transport that reports the exit but never EOF must not
                    // keep the actor alive forever; finish after a short drain.
                    if let Some((code, since)) = self.pending_exit
                        && since.elapsed() >= EXIT_DRAIN_TIMEOUT
                    {
                        self.finish(code, false);
                        break;
                    }
                    // Resizes are coalesced: only the newest pending size is
                    // applied, once per tick, after draining output that
                    // arrived before it. A drag through many widths costs one
                    // reflow instead of one per frame. The PTY is synced
                    // separately once the size settles (see flush_pty_sync).
                    if !self.resize_hold
                        && let Some((cols, rows)) = self.pending_resize.take()
                        && let Some(code) = self.apply_resize(cols, rows, &feed_rx)
                    {
                        self.finish(code, false);
                        break;
                    }
                    if self.pending_sync
                        && !self.pty_hold
                        && self.last_apply.elapsed() >= PTY_SYNC_SETTLE
                    {
                        self.flush_pty_sync();
                    }
                    // A hold set at drag start releases on its own after a
                    // while, so a drag that dies without a mouse-up cannot
                    // leave the PTY size stale forever.
                    if self.pty_hold && self.pty_hold_since.elapsed() >= HOLD_TIMEOUT {
                        self.pty_hold = false;
                    }
                    if self.resize_hold
                        && self.resize_hold_since.elapsed() >= HOLD_TIMEOUT
                    {
                        self.resize_hold = false;
                    }
                    // vte buffers DEC 2026 updates but leaves the deadline
                    // to the host; poll it so a stalled program cannot trap
                    // output in the sync buffer forever.
                    if let Some(output) = self.terminal.flush_sync_if_expired() {
                        self.apply_output(output);
                        self.dirty = true;
                    }
                    // The repair moves grid rows. A splitter drag keeps the
                    // grid frozen, so a settle armed just before the drag must
                    // wait (and may expire) instead of shifting it mid-gesture.
                    if !self.resize_hold
                        && !self.pty_hold
                        && self.terminal.settle_post_resize_repaint()
                    {
                        self.dirty = true;
                    }
                    if self.dirty {
                        self.publish(false);
                    }
                    // Re-reading the viewport costs a String per row; skip it
                    // when nothing was drawn since the last observation. The
                    // time-based transitions are handled by `tick` below.
                    if self.last_screen.elapsed() >= screen_poll_for(self.frame_interval)
                        && self.tracker.tracks_screen()
                        // A synchronized update repaints the grid in place; the
                        // live viewport is half-drawn until the hold releases,
                        // so reading it here would flicker an agent badge. The
                        // 150 ms flush bounds how long this can defer a poll.
                        && !self.terminal.synchronized()
                        && (self.terminal.generation() != self.last_screen_generation
                            || self.tracker.needs_idle_confirmation()
                            || self.tracker.needs_screen_refresh())
                    {
                        self.observe_screen();
                    }
                    let change = self.tracker.tick(self.now_ms());
                    if change.changed() {
                        self.sync_meta(change, false);
                    }
                }
            }
            if retune {
                tick_interval = self.frame_interval;
                tick = crossbeam_channel::tick(tick_interval);
            }
        }

        // Only a loop that ended without an explicit exit (a command channel
        // closing, for example) was killed; a normal exit already finished.
        if !self.exited {
            // The handle may have been dropped without a `Kill` command fitting
            // in the bounded queue. Close the PTY/stream explicitly instead of
            // relying on backend destruction to terminate the child.
            self.backend.close();
            self.publish_now();
            self.finish(None, true);
        }
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn sync_meta(&mut self, change: MetaChange, force: bool) {
        // Most calls come from an output chunk that changed nothing the UI
        // shows. Building the snapshot (several `String`s plus the activity
        // window) and taking the lock the UI reads cost more than the event,
        // so decide first and snapshot only when a wake-up is due.
        if !(change.changed() || force || self.last_meta.elapsed() >= Duration::from_millis(250)) {
            return;
        }
        let snapshot = self.tracker.snapshot();
        *self.meta.lock() = Arc::new(snapshot);
        let _ = self.events.try_send(SessionEvent::Meta);
        self.last_meta = Instant::now();
    }

    fn handle_command(&mut self, command: Command, feed_rx: &CbReceiver<Feed>) -> bool {
        match command {
            Command::Write(bytes) => {
                let change = self.tracker.input(self.now_ms());
                self.sync_meta(change, false);
                self.write_pty(&bytes);
                true
            }
            Command::WritePointer(bytes) => {
                self.write_pty(&bytes);
                true
            }
            Command::WriteText(text) => {
                // The program may have enabled Win32 input mode in output
                // that is already queued behind this command; parse it first
                // so non-ASCII text is encoded for the mode actually in force.
                if let Some(code) = self.drain_before_command(feed_rx, 64 * 1024) {
                    return self.finish(code, false);
                }
                let change = self.tracker.input(self.now_ms());
                self.sync_meta(change, false);
                let bytes = encode_text(&text, self.terminal.modes());
                self.write_pty(&bytes);
                true
            }
            Command::Paste(text) => {
                // Bracketed-paste mode may have been enabled by output that
                // is already queued behind this command; parse it first so the
                // paste encoding uses the mode the program actually set.
                if let Some(code) = self.drain_before_command(feed_rx, 64 * 1024) {
                    return self.finish(code, false);
                }
                let change = self.tracker.input(self.now_ms());
                self.sync_meta(change, false);
                let modes = self.terminal.modes();
                if let Err(error) = self.backend.paste(&text, modes) {
                    self.emit_error(format!("write failed: {error}"));
                }
                true
            }
            Command::Resize {
                cols,
                rows,
                immediate,
            } => {
                // Coalesce: rapid resizes overwrite each other and the newest
                // one is applied on the next tick after draining output that
                // arrived before it. One reflow per tick instead of one per
                // frame during a splitter drag.
                //
                // A size is also a heartbeat for an active drag hold. Without
                // this, a drag longer than HOLD_TIMEOUT would silently resume
                // intermediate reflows and PTY syncs mid-gesture.
                if self.resize_hold {
                    self.resize_hold_since = Instant::now();
                }
                if self.pty_hold {
                    self.pty_hold_since = Instant::now();
                }
                if immediate && !self.resize_hold && !self.pty_hold {
                    if let Some(code) = self.apply_resize(cols, rows, feed_rx) {
                        return self.finish(code, false);
                    }
                    self.flush_pty_sync();
                } else {
                    self.pending_resize = Some((cols, rows));
                }
                true
            }
            Command::HoldPty(held) => {
                // A splitter drag holds PTY syncs so the program never sees
                // intermediate widths; releasing the hold applies a pending
                // resize right away and flushes the settled size immediately
                // instead of waiting out PTY_SYNC_SETTLE.
                self.pty_hold = held;
                if held {
                    self.pty_hold_since = Instant::now();
                } else {
                    if let Some((cols, rows)) = self.pending_resize.take()
                        && let Some(code) = self.apply_resize(cols, rows, feed_rx)
                    {
                        return self.finish(code, false);
                    }
                    self.flush_pty_sync();
                }
                true
            }
            Command::HoldResize(held) => {
                self.resize_hold = held;
                if held {
                    self.resize_hold_since = Instant::now();
                } else if let Some((cols, rows)) = self.pending_resize.take()
                    && let Some(code) = self.apply_resize(cols, rows, feed_rx)
                {
                    return self.finish(code, false);
                }
                true
            }
            Command::Scroll(delta) => {
                self.terminal.scroll(delta);
                // A wheel throws several events per frame; go through the
                // normal latest-wins publish instead of allocating a snapshot
                // (and a scrollback copy) for each one.
                self.dirty = true;
                self.publish(false);
                true
            }
            Command::ScrollToBottom => {
                self.terminal.scroll_to_bottom();
                self.dirty = true;
                self.publish(false);
                true
            }
            Command::ScrollTo(offset) => {
                self.terminal.scroll_to(offset);
                self.dirty = true;
                self.publish(false);
                true
            }
            Command::Search {
                query,
                limit,
                reply,
            } => {
                let matches = self.terminal.search(&query, limit);
                let generation = self.terminal.generation();
                let snapshot = SearchSnapshot {
                    query,
                    generation,
                    matches,
                };
                if let Some(reply) = reply {
                    let _ = reply.try_send(snapshot);
                } else {
                    *self.search.lock() = snapshot;
                    let _ = self.events.try_send(SessionEvent::Search);
                }
                true
            }
            Command::CopyRange(range, reply) => {
                let text = self.terminal.text_in_range(range).filter(|t| !t.is_empty());
                if let Some(reply) = reply {
                    let _ = reply.try_send(text);
                } else if let Some(text) = text {
                    let _ = self.events.try_send(SessionEvent::Clipboard(text));
                }
                true
            }
            Command::Focus(focused) => {
                if let Some(code) = self.drain_before_command(feed_rx, 64 * 1024) {
                    return self.finish(code, false);
                }
                if self.terminal.modes().focus_events {
                    self.write_pty(if focused { b"\x1b[I" } else { b"\x1b[O" });
                }
                true
            }
            Command::SetAgent { agent, source } => {
                if agent.is_none() && source == Some(AgentSource::Process) {
                    // A remote probe positively found no agent.
                    self.observe_no_agent();
                    return true;
                }
                // A periodic remote probe repeats the same agent; re-setting
                // it would reset the screen detector and pending-idle state.
                let same = match (&agent, self.tracker.agent()) {
                    (Some(new), Some(current)) => {
                        new.id == current.id && new.version == current.version
                    }
                    (None, None) => true,
                    _ => false,
                };
                if same {
                    return true;
                }
                let change = self.tracker.set_agent(agent, source);
                self.sync_meta(change, true);
                // Apply the agent's screen manifest immediately instead of
                // waiting for the next poll.
                self.observe_screen();
                true
            }
            Command::MarkSeen => {
                let change = self.tracker.mark_seen();
                self.sync_meta(change, false);
                true
            }
            Command::SetCellSize { width, height } => {
                // No frame change: the grid is untouched. The metrics only
                // affect replies to later width/height queries.
                self.terminal.set_cell_size(width, height);
                true
            }
            Command::SetPalette(palette) => {
                if let Some(code) = self.drain_before_command(feed_rx, 64 * 1024) {
                    return self.finish(code, false);
                }
                // Capture the palette an agent saw before replacing it. Even
                // programs that opt into DEC 2031 need their committed
                // scrollback remapped.
                self.sync_cached_terminal_palette();
                self.terminal.set_palette(palette);
                if let Some(report) = self.terminal.color_scheme_report() {
                    self.write_pty(&report);
                }
                // Colours are baked into the frame, so the next frame has to be
                // rebuilt even though no bytes arrived.
                self.publish_now();
                true
            }
            Command::SetLineTimestamps(enabled) => {
                self.line_timestamps
                    .set_enabled(enabled, self.terminal.total_rows());
                self.publish_now();
                true
            }
            Command::SetFrameInterval(interval) => {
                // Clamp so a caller cannot starve the UI or make it thrash.
                self.frame_interval = clamp_frame_interval(interval);
                true
            }
            Command::SetVisible(visible) => {
                self.visible = visible;
                if visible {
                    // Show the current screen immediately: the last frame in
                    // the slot is the one that was current when the pane was
                    // hidden, not what the program has drawn since.
                    self.dirty = true;
                    self.publish_now();
                }
                true
            }
            Command::Kill => {
                self.backend.close();
                self.finish(None, true)
            }
        }
    }

    /// Apply the newest coalesced grid resize: drain output that arrived before
    /// it (bounded, ordered), reflow the grid, and publish a frame. The PTY is
    /// not touched here; `flush_pty_sync` forwards the settled size later.
    /// `Some(code)` means the drained queue carried the exit.
    fn apply_resize(
        &mut self,
        cols: u16,
        rows: u16,
        feed_rx: &CbReceiver<Feed>,
    ) -> Option<Option<i32>> {
        // Parse already-arrived output at the old width before reflowing.
        // This is the ordered part of the resize contract.
        let mut budget = 512 * 1024usize;
        let mut pending_exit = None;
        while budget > 0 {
            match feed_rx.try_recv() {
                Ok(Feed::Bytes(bytes)) => {
                    budget = budget.saturating_sub(bytes.len());
                    self.absorb(&bytes);
                }
                Ok(Feed::Exit(code)) => {
                    pending_exit = Some(code);
                    break;
                }
                Ok(Feed::Eof) => self.output_closed = true,
                Ok(Feed::Agent(found)) => self.handle_process_agent(found),
                Ok(Feed::Error(message)) => {
                    self.emit_error(message);
                    pending_exit = Some(None);
                    break;
                }
                Err(_) => break,
            }
        }

        if self.terminal.resize(cols, rows) {
            self.pending_sync = true;
        }
        self.last_apply = Instant::now();
        self.publish_now();
        pending_exit
    }

    /// Tell the backend the current grid size once it has settled. The width is
    /// clamped to [`PTY_MIN_COLS`]: a TUI re-rendering at 2 columns only
    /// poisons the scrollback, so the program keeps a usable width even while
    /// the grid follows a very narrow pane.
    fn flush_pty_sync(&mut self) {
        if !self.pending_sync {
            return;
        }
        let (cols, rows) = self.terminal.size();
        let cols = cols.max(PTY_MIN_COLS);
        if (cols, rows) == self.last_synced {
            self.pending_sync = false;
            return;
        }
        if let Err(error) = self.backend.resize(cols, rows) {
            self.emit_error(format!("resize failed: {error}"));
        } else {
            // A width change is what makes Claude Code's classic (inline)
            // renderer replay its transcript; the terminal has already
            // reflowed the scrollback, so the replay lands as duplicate
            // copies. The line lets a duplicate-output report be correlated
            // with the resize that caused it (see docs/RESIZE.md).
            if cols != self.last_synced.0
                && let Some(agent) = self.tracker.agent()
            {
                log::info!(
                    "session {}: pty width {} -> {cols} while {} is detected; \
                     a classic-renderer agent may replay its transcript",
                    self.id,
                    self.last_synced.0,
                    agent.name
                );
            }
            self.last_synced = (cols, rows);
            self.terminal.note_pty_resize();
        }
        self.pending_sync = false;
    }

    /// Absorb output that is already queued before applying a command whose
    /// result depends on terminal modes (paste, focus reporting). `Some(code)`
    /// means the queued stream carried the exit and the actor should finish.
    fn drain_before_command(
        &mut self,
        feed_rx: &CbReceiver<Feed>,
        budget: usize,
    ) -> Option<Option<i32>> {
        let mut remaining = budget;
        while remaining > 0 {
            match feed_rx.try_recv() {
                Ok(Feed::Bytes(bytes)) => {
                    remaining = remaining.saturating_sub(bytes.len());
                    self.absorb(&bytes);
                }
                Ok(Feed::Exit(code)) => return Some(code),
                Ok(Feed::Eof) => self.output_closed = true,
                Ok(Feed::Agent(found)) => self.handle_process_agent(found),
                Ok(Feed::Error(message)) => {
                    self.emit_error(message);
                    return Some(None);
                }
                Err(_) => break,
            }
        }
        None
    }

    fn handle_feed(&mut self, feed: Feed) -> bool {
        match feed {
            Feed::Bytes(bytes) => {
                self.absorb(&bytes);
                true
            }
            Feed::Eof => {
                self.output_closed = true;
                match self.pending_exit.take() {
                    Some((code, _)) => self.finish(code, false),
                    // The waiter reports the exit separately; wait for it
                    // instead of finishing without an exit code.
                    None => true,
                }
            }
            Feed::Exit(code) => {
                if self.exited {
                    return false;
                }
                // The reader may already have reported EOF (a normal exit
                // races the waiter); otherwise output can still be queued
                // behind this exit. Keep draining until Eof so the final
                // screen is complete.
                if self.output_closed {
                    return self.finish(code, false);
                }
                self.pending_exit = Some((code, Instant::now()));
                true
            }
            Feed::Error(message) => {
                self.pending_exit = None;
                self.emit_error(message);
                self.finish(None, false)
            }
            Feed::Agent(found) => {
                self.handle_process_agent(found);
                true
            }
        }
    }

    /// Apply the process watcher's view of the pane.
    ///
    /// The live process tree is the only attribution source (it survives
    /// restored sessions, wrappers and renamed launchers). Typed commands do
    /// not create agents.
    fn handle_process_agent(&mut self, found: Option<ProcessMatch>) {
        match found {
            Some(found) => {
                let same = self.tracker.agent().is_some_and(|agent| {
                    agent.id == found.agent.id && agent.version == found.agent.version
                });
                if same {
                    return;
                }
                log::debug!(
                    "session {}: agent {} attributed from process {} (pid {})",
                    self.id,
                    found.agent.id,
                    found.name,
                    found.pid
                );
                let change = self
                    .tracker
                    .set_agent(Some(found.agent), Some(AgentSource::Process));
                self.sync_meta(change, true);
                // Turn on screen sampling for this agent immediately instead
                // of waiting for the next poll.
                self.observe_screen();
            }
            None => self.observe_no_agent(),
        }
    }

    /// A process scan or remote probe positively found no agent. Only an agent
    /// attributed by a process can be cleared here; a typed command never
    /// produced one.
    fn observe_no_agent(&mut self) {
        if self.tracker.agent().is_none()
            || self.tracker.agent_source() != Some(AgentSource::Process)
        {
            return;
        }
        let change = self.tracker.set_agent(None, None);
        self.sync_meta(change, true);
    }

    fn absorb(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let output = self.terminal.feed(bytes);
        self.line_timestamps
            .advance_total(self.terminal.total_rows(), SystemTime::now());
        let change = self.tracker.feed(bytes, self.now_ms());
        self.sync_meta(change, false);
        // Answer OSC 7501 `?` queries through the same ordered PTY writer.
        // The reply must leave before the terminal parser's replies to later
        // sequences in this chunk (for example a DA1): the program may be
        // waiting for our capability answer before it emits its first report.
        if let Some(reply) = self.tracker.reply() {
            self.write_pty(&reply);
        }
        if let Some(path) = self.cwd_osc.feed(bytes) {
            let mut reported = self.reported_cwd.lock();
            if reported.as_ref() != Some(&path) {
                *reported = Some(path);
            }
        }
        self.apply_output(output);
        self.dirty = true;
        self.publish(false);
    }

    /// Hand the live viewport to the agent detector. Runs on the actor thread
    /// and reads the same grid the next frame will show.
    fn observe_screen(&mut self) {
        let title = self.tracker.title().unwrap_or_default();
        if self.screen.title != title {
            self.screen.title.clear();
            self.screen.title.push_str(title);
        }
        self.terminal.visible_lines_into(&mut self.screen.lines);
        self.last_screen = Instant::now();
        self.last_screen_generation = self.terminal.generation();
        let change = self.tracker.observe_screen(&self.screen, self.now_ms());
        if change.changed() {
            self.sync_meta(change, false);
        }
    }

    /// Forward side effects produced by the terminal to the UI, pty and
    /// clipboard. Used for normal feeds and for a flushed sync block.
    fn apply_output(&mut self, output: TerminalOutput) {
        if !output.pty_write.is_empty() {
            self.write_pty(&output.pty_write);
        }
        for text in output.clipboard {
            let _ = self.events.try_send(SessionEvent::Clipboard(text));
        }
        if output.bell {
            let _ = self.events.try_send(SessionEvent::Bell);
        }
    }

    fn write_pty(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Err(error) = self.backend.write(bytes) {
            self.emit_error(format!("write failed: {error}"));
        }
    }

    fn finish(&mut self, code: Option<i32>, killed: bool) -> bool {
        // `finish` is idempotent. The loop tail calls it after a normal exit
        // already reported one, and a second call would overwrite the exit
        // code with `None` and claim the pane was killed.
        if self.exited {
            return false;
        }
        self.exited = true;
        // A process that exits mid-update will never send the release. Parse
        // the buffered tail so the final frame is complete; its pty responses
        // are dropped because the child is already gone.
        if self.terminal.flush_sync().is_some() {
            self.dirty = true;
        }
        let now = self.now_ms();
        self.tracker.exit(code, now, killed);
        self.sync_meta(
            MetaChange {
                status: true,
                exited: true,
                ..MetaChange::default()
            },
            true,
        );
        self.publish_now();
        let _ = self.events.try_send(SessionEvent::Exited { code });
        false
    }

    fn publish(&mut self, force: bool) {
        // A hidden pane keeps its dirty flag but builds no snapshot; it catches
        // up with one forced publish when it becomes visible again.
        if !self.visible && !force {
            self.dirty = true;
            return;
        }
        if !force && self.last_publish.elapsed() < self.frame_interval {
            return;
        }
        self.publish_now();
    }

    fn publish_now(&mut self) {
        self.sync_cached_terminal_palette();
        let mut frame = self.terminal.frame();
        if let Some(source) = self.cached_terminal_palette {
            let target = *self.terminal.palette();
            if self.terminal.reports_color_scheme() {
                frame.remap_cached_terminal_palette_scrollback(&source, &target);
            } else {
                frame.remap_cached_terminal_palette(&source, &target);
            }
        }
        frame.row_timestamps = self.line_timestamps.stamp_frame(&frame, SystemTime::now());
        let frame = Arc::new(frame);
        if self.frames.publish(frame) {
            log::trace!("publishing frame for session {}", self.id);
        }
        self.dirty = false;
        self.last_publish = Instant::now();
    }

    /// Remember the startup palette for any detected agent. Programs using
    /// mode 2031 repaint the live screen from the new palette themselves, but
    /// their committed scrollback still needs the compatibility remap.
    fn sync_cached_terminal_palette(&mut self) {
        if self.tracker.agent().is_some() {
            self.cached_terminal_palette
                .get_or_insert(*self.terminal.palette());
        } else {
            self.cached_terminal_palette = None;
        }
    }

    fn emit_error(&self, message: String) {
        log::warn!("session error: {message}");
        let _ = self.events.try_send(SessionEvent::Error(message));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cob_agent::SessionStatus;
    #[cfg(windows)]
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    #[test]
    fn active_line_time_updates_then_freezes_on_the_next_line() {
        let started = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        let refreshed = started + Duration::from_secs(1);
        let completed = started + Duration::from_secs(2);
        let later = started + Duration::from_secs(3);
        let mut timestamps = LineTimestamps::default();
        timestamps.set_enabled(true, 2);

        let mut frame = Frame::empty(4, 2);
        frame.cells[0].ch = 'A';
        assert_eq!(timestamps.stamp_frame(&frame, started)[0], Some(started));
        assert_eq!(
            timestamps.stamp_frame(&frame, refreshed)[0],
            Some(refreshed),
            "the active line's provisional time follows output"
        );

        // The cursor moving to a new line freezes the previous line's time.
        frame.cells[frame.cols as usize].ch = 'B';
        frame.cursor.row = 1;
        assert_eq!(
            timestamps.stamp_frame(&frame, completed)[0],
            Some(completed)
        );
        assert_eq!(timestamps.stamp_frame(&frame, later)[0], Some(completed));
        assert_eq!(timestamps.stamp_frame(&frame, later)[1], Some(later));

        // Clear-screen writes blank the row, so reused content starts fresh.
        frame.cells[0].ch = ' ';
        frame.cells[frame.cols as usize].ch = ' ';
        assert_eq!(timestamps.stamp_frame(&frame, later)[0], None);
        frame.cells[0].ch = 'C';
        frame.cursor.row = 0;
        assert_eq!(timestamps.stamp_frame(&frame, later)[0], Some(later));
    }

    #[test]
    fn fast_output_timestamps_every_new_physical_line() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        let mut timestamps = LineTimestamps::default();
        timestamps.set_enabled(true, 2);
        timestamps.advance_total(5, now);

        let mut frame = Frame::empty(4, 2);
        frame.history_size = 3;
        frame.cells[0].ch = 'A';
        frame.cells[4].ch = 'B';
        frame.cursor.row = 1;
        let row_times = timestamps.stamp_frame(&frame, now);
        assert_eq!(row_times, vec![Some(now), Some(now)]);
    }

    fn wait_for_text(handle: &SessionHandle, needle: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(frame) = handle.frames.peek() {
                if frame.visible_text().contains(needle) {
                    return true;
                }
            }
            thread::sleep(Duration::from_millis(15));
        }
        false
    }

    fn first_visible_content(frame: &Frame) -> Option<String> {
        frame
            .visible_text()
            .lines()
            .find(|line| !line.trim().is_empty())
            .map(str::to_string)
    }

    fn wait_for_size(handle: &SessionHandle, cols: u16, rows: u16) -> Arc<Frame> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(frame) = handle.frames.peek() {
                if frame.cols == cols && frame.rows == rows {
                    return frame;
                }
            }
            assert!(
                Instant::now() < deadline,
                "frame did not reach {cols}x{rows}"
            );
            thread::sleep(Duration::from_millis(15));
        }
    }

    fn wait_for_status(handle: &SessionHandle, status: SessionStatus, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if handle.meta.lock().status == status {
                return true;
            }
            thread::sleep(Duration::from_millis(15));
        }
        false
    }

    /// Poll the published metadata until `check` holds. The condition is the
    /// barrier; the short sleep only yields the actor thread between reads.
    fn wait_for_meta(
        handle: &SessionHandle,
        what: &str,
        timeout: Duration,
        check: impl Fn(&SessionMeta) -> bool,
    ) -> Arc<SessionMeta> {
        let deadline = Instant::now() + timeout;
        loop {
            let meta = handle.meta();
            if check(&meta) {
                return meta;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; meta = {meta:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Wait for the next byte write on the stream transport.
    fn recv_stream_write(peer: &mut StreamPeer, timeout_message: &str) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match peer.commands.try_recv() {
                Ok(StreamCommand::Write(bytes)) => return bytes,
                Ok(other) => panic!("unexpected stream command: {other:?}"),
                Err(_) if Instant::now() >= deadline => panic!("{timeout_message}"),
                Err(_) => thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    #[test]
    fn a_published_frame_wakes_the_ui_and_latest_wins() {
        let (sink, wake) = FrameSink::new();
        assert!(
            sink.take().is_none(),
            "nothing published before the actor runs"
        );

        sink.publish(Arc::new(Frame::empty(4, 2)));
        wake.recv_blocking().expect("publish must wake the UI");
        assert!(sink.take().is_some(), "the wake must arrive with a frame");

        // Two frames land before the UI wakes: the one-shot wake coalesces and
        // `take` hands out the newest complete frame, never the older one.
        sink.publish(Arc::new(Frame::empty(5, 2)));
        sink.publish(Arc::new(Frame::empty(6, 2)));
        wake.recv_blocking()
            .expect("the queued wake is delivered once");
        let frame = sink.take().expect("frame after wake");
        assert_eq!((frame.cols, frame.rows), (6, 2));
        assert!(sink.take().is_none(), "take empties the latest-wins slot");
    }

    #[test]
    fn an_unchanged_picture_is_published_only_once() {
        let (sink, wake) = FrameSink::new();
        let first = Frame::empty(4, 2);
        assert!(sink.publish(Arc::new(first.clone())));
        wake.recv_blocking()
            .expect("the first picture wakes the UI");
        assert!(sink.take().is_some());

        // Output that bumps only the generation counter (OSC replies, a
        // redraw of the same cells) must not become another repaint.
        let mut same = first.clone();
        same.generation += 3;
        assert!(!sink.publish(Arc::new(same)));
        assert!(
            sink.take().is_none(),
            "an unchanged picture must not reach the frame slot"
        );
        assert!(
            wake.try_recv().is_err(),
            "an unchanged picture must not wake the UI"
        );

        // A real change still goes through.
        let mut changed = first;
        changed.cursor.col = 2;
        assert!(sink.publish(Arc::new(changed)));
        assert!(wake.try_recv().is_ok());
        assert_eq!(
            sink.take().expect("changed picture").cursor.col,
            2,
            "the UI gets the newest picture"
        );
    }

    #[test]
    fn stream_output_wakes_the_ui_with_the_matching_frame() {
        let (handle, peer) =
            spawn_stream(20, 4, 100, "wake-test".to_string()).expect("spawn stream");

        // Drain the initial frame and any wake that belongs to it.
        let deadline = Instant::now() + Duration::from_secs(2);
        while handle.frames.take().is_none() {
            assert!(Instant::now() < deadline, "no initial frame");
            thread::sleep(Duration::from_millis(5));
        }
        while handle.wake().try_recv().is_ok() {}

        peer.output(b"WOKEN");
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            // Only consume a frame when a wake announced one; taking without a
            // wake would hide the very coupling this test pins down.
            if handle.wake().try_recv().is_ok() {
                let frame = handle.frames.take().expect("a wake always has a frame");
                if frame.visible_text().contains("WOKEN") {
                    return;
                }
            }
            assert!(
                Instant::now() < deadline,
                "output never woke the UI with a frame"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// A pane in a background tab must not build frames for a picture nobody
    /// paints, and must show the current screen the moment it comes back.
    #[test]
    fn a_hidden_session_stops_building_frames_until_it_is_shown_again() {
        let (handle, peer) =
            spawn_stream(20, 4, 100, "hidden-session".to_string()).expect("spawn stream");

        // Drain the initial frame and any wake that belongs to it.
        let deadline = Instant::now() + Duration::from_secs(2);
        while handle.frames.take().is_none() {
            assert!(Instant::now() < deadline, "no initial frame");
            thread::sleep(Duration::from_millis(5));
        }
        while handle.wake().try_recv().is_ok() {}

        handle.set_visible(false);
        // Commands and output travel on separate channels; let the actor see
        // the visibility change before the bytes arrive, then drop anything
        // that was already in flight.
        thread::sleep(Duration::from_millis(120));
        while handle.frames.take().is_some() {}

        peer.output(b"HIDDEN OUTPUT\r\n");
        thread::sleep(Duration::from_millis(300));
        assert!(
            handle.frames.peek().is_none(),
            "a hidden session must not build viewport snapshots"
        );

        handle.set_visible(true);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Some(frame) = handle.frames.peek() {
                if frame.visible_text().contains("HIDDEN OUTPUT") {
                    return;
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("showing the pane must publish the current screen");
    }

    #[test]
    fn scrollback_search_runs_on_the_actor_and_reports_history_lines() {
        let (handle, peer) = spawn_stream(24, 4, 100, "search".to_string()).expect("spawn stream");
        for index in 0..10 {
            peer.output(format!("line {index}\r\n").as_bytes());
        }
        assert!(wait_for_text(&handle, "line 9", Duration::from_secs(2)));

        handle.search("LINE 2", 50);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let snapshot = handle.search_results();
            if snapshot.query == "LINE 2" {
                assert_eq!(snapshot.matches.len(), 1, "{snapshot:?}");
                // The line has already scrolled off the four-row screen.
                assert!(snapshot.matches[0].line < 0, "{snapshot:?}");
                assert!(snapshot.generation > 0);
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("the actor never published search results");
    }

    #[test]
    fn the_session_title_comes_from_the_meta_tracker() {
        let (handle, peer) = spawn_stream(40, 10, 200, "title".to_string()).expect("spawn stream");
        peer.output(b"\x1b]0;deploy logs\x07");
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if handle.meta().title.as_deref() == Some("deploy logs") {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("metadata never carried the OSC title");
    }

    #[test]
    fn a_flood_larger_than_the_feed_queue_arrives_completely() {
        let (handle, peer) =
            spawn_stream(120, 40, 1000, "flood".to_string()).expect("spawn stream");
        // 600 chunks of 2000 bytes is well past FEED_CAPACITY, so the producer
        // thread has to block on a full queue instead of buffering everything.
        let producer = thread::spawn(move || {
            let chunk = vec![b'x'; 2000];
            for _ in 0..600 {
                peer.output(&chunk);
            }
            peer.output(b"\r\nEND-OF-FLOOD\r\n");
        });
        assert!(
            wait_for_text(&handle, "END-OF-FLOOD", Duration::from_secs(20)),
            "the tail of a flood was lost"
        );
        producer.join().expect("producer thread");
    }

    /// A backend whose writes wait for a gate, so a test can fill the command
    /// queue deterministically instead of racing a fast actor.
    struct GatedBackend {
        gate: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        entered: Arc<AtomicUsize>,
        writes: Arc<AtomicUsize>,
        closes: Arc<AtomicUsize>,
    }

    impl Backend for GatedBackend {
        fn write(&mut self, _bytes: &[u8]) -> anyhow::Result<()> {
            self.entered.fetch_add(1, Ordering::SeqCst);
            let (lock, wake) = &*self.gate;
            let mut open = lock.lock().expect("gate lock");
            while !*open {
                open = wake.wait(open).expect("gate wait");
            }
            self.writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn resize(&mut self, _cols: u16, _rows: u16) -> anyhow::Result<()> {
            Ok(())
        }

        fn close(&mut self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_slow_actor_backpressures_the_command_queue() {
        let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let writes = Arc::new(AtomicUsize::new(0));
        let backend: Box<dyn Backend> = Box::new(GatedBackend {
            gate: gate.clone(),
            entered: Arc::new(AtomicUsize::new(0)),
            writes: writes.clone(),
            closes: Arc::new(AtomicUsize::new(0)),
        });
        let (_feed_tx, feed_rx) = crossbeam_channel::bounded(FEED_CAPACITY);
        let handle = spawn_actor(
            ActorConfig {
                cols: 20,
                rows: 4,
                scrollback: 100,
                label: "slow".to_string(),
                kind: SessionKind::Local,
                shell_pid: None,
                palette: Palette::default(),
                black_background_is_default: false,
            },
            backend,
            feed_rx,
        )
        .expect("spawn actor");

        let total = COMMAND_CAPACITY * 2;
        let sent = Arc::new(AtomicUsize::new(0));
        let producer_sent = sent.clone();
        let producer = thread::spawn(move || {
            for _ in 0..total {
                handle.write(b"x");
                producer_sent.fetch_add(1, Ordering::SeqCst);
            }
            handle
        });

        // The actor takes one command and then blocks inside the gated write,
        // so the producer can only fill the queue itself.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let before = sent.load(Ordering::SeqCst);
            thread::sleep(Duration::from_millis(50));
            let after = sent.load(Ordering::SeqCst);
            if after == before && before > 0 {
                break;
            }
            assert!(Instant::now() < deadline, "the producer never stalled");
        }
        let queued = sent.load(Ordering::SeqCst);
        assert!(
            queued <= COMMAND_CAPACITY + 1,
            "the command queue grew past its bound: {queued} accepted"
        );
        assert!(
            queued < total,
            "an unbounded queue accepted every write before the actor ran: {queued}"
        );

        // Opening the gate drains the queue; no input byte may be dropped.
        {
            let (lock, wake) = &*gate;
            *lock.lock().expect("gate lock") = true;
            wake.notify_all();
        }
        let _handle = producer.join().expect("producer thread");
        let deadline = Instant::now() + Duration::from_secs(10);
        while writes.load(Ordering::SeqCst) < total {
            assert!(
                Instant::now() < deadline,
                "writes were dropped: {} of {total} reached the backend",
                writes.load(Ordering::SeqCst)
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(sent.load(Ordering::SeqCst), total);
    }

    #[test]
    fn a_dropped_handle_closes_the_backend_when_kill_cannot_be_queued() {
        let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let entered = Arc::new(AtomicUsize::new(0));
        let writes = Arc::new(AtomicUsize::new(0));
        let closes = Arc::new(AtomicUsize::new(0));
        let backend: Box<dyn Backend> = Box::new(GatedBackend {
            gate: gate.clone(),
            entered: entered.clone(),
            writes: writes.clone(),
            closes: closes.clone(),
        });
        let (_feed_tx, feed_rx) = crossbeam_channel::bounded(FEED_CAPACITY);
        let handle = spawn_actor(
            ActorConfig {
                cols: 20,
                rows: 4,
                scrollback: 100,
                label: "disconnect".to_string(),
                kind: SessionKind::Local,
                shell_pid: None,
                palette: Palette::default(),
                black_background_is_default: false,
            },
            backend,
            feed_rx,
        )
        .expect("spawn actor");

        // Wait until the actor is blocked inside the first write, then fill
        // every remaining command slot so `SessionHandle::drop`'s
        // `try_send(Kill)` cannot fit.
        handle.write(b"x");
        let deadline = Instant::now() + Duration::from_secs(5);
        while entered.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the actor never started writing");
            thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..COMMAND_CAPACITY {
            handle.write(b"x");
        }
        drop(handle);
        assert_eq!(closes.load(Ordering::SeqCst), 0);

        {
            let (lock, wake) = &*gate;
            *lock.lock().expect("gate lock") = true;
            wake.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while closes.load(Ordering::SeqCst) == 0 {
            assert!(
                Instant::now() < deadline,
                "the actor exited on a closed command channel without closing its backend"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            closes.load(Ordering::SeqCst),
            1,
            "close must run exactly once"
        );
        assert_eq!(
            writes.load(Ordering::SeqCst),
            COMMAND_CAPACITY + 1,
            "queued writes must drain before the channel disconnect"
        );
    }

    #[test]
    fn a_stalled_stream_transport_backpressures_the_actor() {
        let (handle, mut peer) =
            spawn_stream(40, 8, 200, "stream-backpressure".to_string()).expect("spawn stream");
        let total = (COMMAND_CAPACITY + STREAM_COMMAND_CAPACITY) * 2;
        let sent = Arc::new(AtomicUsize::new(0));
        let producer_sent = sent.clone();
        let producer = thread::spawn(move || {
            for _ in 0..total {
                handle.write(b"y");
                producer_sent.fetch_add(1, Ordering::SeqCst);
            }
            handle
        });

        // Nobody drains `peer.commands`, so both bounded queues fill and the
        // producer blocks. Without the bounds every write was buffered.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let before = sent.load(Ordering::SeqCst);
            thread::sleep(Duration::from_millis(50));
            let after = sent.load(Ordering::SeqCst);
            if after == before && before > 0 {
                break;
            }
            assert!(Instant::now() < deadline, "the producer never stalled");
        }
        let queued = sent.load(Ordering::SeqCst);
        assert!(
            queued < total,
            "the stream queues accepted every write: {queued}"
        );

        let mut forwarded = 0usize;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match peer.commands.try_recv() {
                Ok(StreamCommand::Write(_)) => forwarded += 1,
                Ok(other) => panic!("unexpected stream command: {other:?}"),
                Err(_) if forwarded == total => break,
                Err(_) => {
                    assert!(
                        Instant::now() < deadline,
                        "the stream transport lost writes: {forwarded} of {total}"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
        let _handle = producer.join().expect("producer thread");
        assert_eq!(forwarded, total);
    }

    #[test]
    fn a_normal_exit_is_reported_once() {
        let (handle, peer) =
            spawn_stream(40, 10, 200, "exit-once".to_string()).expect("spawn stream");
        peer.exit(Some(3));
        peer.eof();

        // Collect events until the exit is visible in the metadata.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !handle.meta().ended_ms.is_some() {
            thread::sleep(Duration::from_millis(10));
        }
        // Give the actor loop time to run its tail; a second finish would
        // publish a duplicate `Exited` event here.
        thread::sleep(Duration::from_millis(150));

        let mut exits = Vec::new();
        while let Ok(event) = handle.events.try_recv() {
            if let SessionEvent::Exited { code } = event {
                exits.push(code);
            }
        }
        assert_eq!(exits, vec![Some(3)], "exit was reported more than once");

        let meta = handle.meta();
        assert_eq!(meta.exit_code, Some(3));
        // Exit code 3 is not success, and the process was not killed.
        assert_eq!(meta.status, SessionStatus::Error);
    }

    #[test]
    fn output_queued_after_an_exit_is_parsed_before_finishing() {
        // The waiter and the PTY reader are separate threads, so the exit can
        // reach the actor before the final chunk. Finishing immediately used
        // to drop that chunk; it must be drained until EOF.
        let (handle, peer) =
            spawn_stream(60, 6, 200, "exit-tail".to_string()).expect("spawn stream");
        peer.exit(Some(0));
        peer.output(b"TAIL-AFTER-EXIT");
        peer.eof();
        assert!(
            wait_for_text(&handle, "TAIL-AFTER-EXIT", Duration::from_secs(2)),
            "the output queued after the exit was dropped"
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && handle.meta().exit_code.is_none() {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(handle.meta().exit_code, Some(0));
    }

    #[test]
    fn an_exit_after_eof_finishes_without_waiting_for_the_drain_timeout() {
        let (handle, peer) =
            spawn_stream(40, 6, 200, "eof-first".to_string()).expect("spawn stream");
        peer.output(b"last bytes");
        peer.eof();
        thread::sleep(Duration::from_millis(50));
        peer.exit(Some(0));
        let deadline = Instant::now() + Duration::from_millis(1000);
        while Instant::now() < deadline && handle.meta().ended_ms.is_none() {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            handle.meta().ended_ms.is_some(),
            "an exit after EOF waited for the drain timeout"
        );
    }

    #[test]
    fn a_palette_change_recolors_the_next_frame() {
        let (handle, peer) = spawn_stream(20, 4, 100, "palette".to_string()).expect("spawn stream");
        peer.output(b"hi");
        assert!(wait_for_text(&handle, "hi", Duration::from_secs(2)));

        let desired = cob_term_core::Rgb::new(1, 2, 3);
        let mut palette = Palette::default();
        palette.foreground = desired;
        // Cells inherit the default foreground until a program sets one.
        handle.set_palette(palette);

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(frame) = handle.frames.peek()
                && frame.cell(0, 0).is_some_and(|cell| cell.fg == desired)
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the frame kept the old palette after set_palette"
            );
            thread::sleep(Duration::from_millis(15));
        }
    }

    #[test]
    fn a_theme_switch_remaps_agent_startup_colors() {
        for (id, name, binary, accent) in [
            ("codex", "OpenAI Codex", "codex", "#d6dbe2"),
            ("claude", "Claude Code", "claude", "#d97757"),
        ] {
            let (handle, peer) =
                spawn_stream(20, 4, 100, format!("{id}-palette")).expect("spawn stream");
            handle.set_agent(Some(AgentRef::new(id, name, binary, accent)));
            assert!(wait_for_agent(&handle, Some(id), Duration::from_secs(2)));

            let source = Palette::default();
            handle.set_palette(source);
            // This is the shape of an agent's cached monochrome composer fill:
            // true colour lifted slightly from the terminal background.
            peer.output(b"\x1b[48;2;30;30;36mX\x1b[0m");
            assert!(wait_for_text(&handle, "X", Duration::from_secs(2)));

            let target = Palette {
                background: cob_term_core::Rgb::new(246, 241, 232),
                foreground: cob_term_core::Rgb::new(56, 58, 66),
                ..Palette::default()
            };
            handle.set_palette(target);

            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(frame) = handle.frames.peek()
                    && let Some(cell) = frame.cell(0, 0)
                    && cell.ch == 'X'
                    && cell.bg.r > 220
                {
                    assert!(!cell.bg_default);
                    assert_eq!(cell.fg, target.foreground);
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "{id}'s cached dark fill did not follow the light theme"
                );
                thread::sleep(Duration::from_millis(15));
            }
        }
    }

    #[test]
    fn an_opted_in_agent_remaps_scrollback_but_leaves_its_live_screen_to_repaint() {
        let source = Palette {
            background: cob_term_core::Rgb::from_hex(0x0a0e13),
            foreground: cob_term_core::Rgb::from_hex(0xdbe4ee),
            ..Palette::default()
        };
        let target = Palette {
            background: cob_term_core::Rgb::from_hex(0xf7f9fc),
            foreground: cob_term_core::Rgb::from_hex(0x1b2330),
            ..Palette::default()
        };
        let comment = cob_term_core::Rgb::from_hex(0xd7d787);
        let added = cob_term_core::Rgb::from_hex(0x005f00);

        let (handle, peer) =
            spawn_stream(20, 4, 100, "opted-in-scrollback".to_string()).expect("spawn stream");
        handle.set_palette(source);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(frame) = handle.frames.peek()
                && frame
                    .cell(frame.rows as usize - 1, frame.cols as usize - 1)
                    .is_some_and(|cell| cell.bg == source.background)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the source palette never reached the terminal"
            );
            thread::sleep(Duration::from_millis(15));
        }
        handle.set_agent(Some(AgentRef::new(
            "claude",
            "Claude Code",
            "claude",
            "#d97757",
        )));
        assert!(wait_for_agent(
            &handle,
            Some("claude"),
            Duration::from_secs(2)
        ));

        // These are the representative dark-agent colours from the report:
        // an xterm-256 comment, a green diff fill, and truecolour white text.
        peer.output(b"\x1b[?2031h");
        peer.output(b"\x1b[38;5;186m# comment\x1b[0m\r\n");
        peer.output(b"\x1b[48;5;22m\x1b[38;2;255;255;255mD diff\x1b[0m\r\n");
        for line in 0..8 {
            peer.output(format!("tail {line}\r\n").as_bytes());
        }
        peer.output(b"\x1b[38;5;186mZ\x1b[0m");
        assert!(wait_for_text(&handle, "Z", Duration::from_secs(2)));

        handle.set_palette(target);
        let live_fg = {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(frame) = handle.frames.peek()
                    && frame.display_offset == 0
                    && frame
                        .cell(frame.rows as usize - 1, frame.cols as usize - 1)
                        .is_some_and(|cell| cell.bg == target.background)
                    && let Some(cell) = frame.cells.iter().find(|cell| cell.ch == 'Z')
                {
                    break cell.fg;
                }
                assert!(
                    Instant::now() < deadline,
                    "the theme switch never reached the live frame"
                );
                thread::sleep(Duration::from_millis(15));
            }
        };
        assert_eq!(
            live_fg, comment,
            "an opted-in agent owns its live screen and must not be remapped twice"
        );

        handle.scroll_to(100);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(frame) = handle.frames.peek()
                && frame.display_offset >= frame.rows as usize
                && frame.visible_text().contains("# comment")
            {
                let comment_cell = frame.cell(0, 0).expect("comment cell");
                assert_eq!(comment_cell.ch, '#');
                assert_ne!(
                    comment_cell.fg, comment,
                    "committed scrollback comments must follow the theme"
                );
                assert!(
                    comment_cell.fg.r < 120,
                    "the pale yellow comment stayed unreadable: {:?}",
                    comment_cell.fg
                );

                let diff_cell = frame.cell(1, 0).expect("diff cell");
                assert_eq!(diff_cell.ch, 'D');
                assert_ne!(
                    diff_cell.bg, added,
                    "the dark green diff fill stayed on the old theme"
                );
                assert!(diff_cell.bg.g > 200);
                assert!(
                    diff_cell.fg.r < 120,
                    "the white diff text stayed on the old theme: {:?}",
                    diff_cell.fg
                );
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the scrolled-back transcript never followed the theme"
            );
            thread::sleep(Duration::from_millis(15));
        }
    }

    #[test]
    fn a_theme_switch_reports_the_new_scheme_to_an_opted_in_program() {
        let (handle, mut peer) =
            spawn_stream(20, 4, 100, "scheme".to_string()).expect("spawn stream");
        // The trailing text makes the mode change observable through the same
        // newest-frame contract the renderer uses.
        peer.output(b"\x1b[?2031hSCHEME-READY");
        assert!(wait_for_text(
            &handle,
            "SCHEME-READY",
            Duration::from_secs(2)
        ));

        handle.set_palette(Palette {
            background: cob_term_core::Rgb::new(255, 255, 255),
            ..Palette::default()
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match peer.commands.try_recv() {
                Ok(StreamCommand::Write(bytes)) => {
                    assert_eq!(bytes, b"\x1b[?997;2n");
                    break;
                }
                Ok(other) => panic!("unexpected stream command: {other:?}"),
                Err(_) => assert!(
                    Instant::now() < deadline,
                    "theme switch did not report the light scheme"
                ),
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn screen_manifest_updates_agent_status() {
        let (handle, peer) =
            spawn_stream(60, 10, 500, "screen-test".to_string()).expect("spawn stream");
        handle.set_agent(Some(AgentRef::new(
            "claude",
            "Claude Code",
            "claude",
            "#d97757",
        )));

        peer.output(
            b"\x1b[2J\x1b[HDo you want to proceed?\r\n\xe2\x9d\xaf 1. Yes\r\n  2. No\r\nEsc to cancel",
        );
        assert!(
            wait_for_status(&handle, SessionStatus::Blocked, Duration::from_secs(2)),
            "permission prompt was not detected"
        );

        peer.output("\x1b[2J\x1b[H──────────\r\n❯ \r\n──────────".as_bytes());
        assert!(
            wait_for_status(&handle, SessionStatus::Idle, Duration::from_secs(2)),
            "idle prompt was not detected"
        );
    }

    #[test]
    fn canonical_query_reply_precedes_later_parser_replies() {
        let (handle, mut peer) =
            spawn_stream(60, 10, 500, "query-test".to_string()).expect("spawn stream");
        // A capability query followed in the same chunk by a DA1 request.
        peer.output(b"\x1b]7501;?\x1b\\\x1b[c");

        let reply = recv_stream_write(&mut peer, "OSC 7501 query reply never reached the PTY");
        assert_eq!(
            reply,
            cob_agent::REPLY.as_bytes(),
            "the query is answered with our capability reply"
        );
        let da1 = recv_stream_write(&mut peer, "DA1 reply never reached the PTY");
        assert!(
            da1.starts_with(b"\x1b[") && da1.ends_with(b"c"),
            "the later terminal parser reply must follow, got {da1:?}"
        );
        assert_ne!(da1, reply);
        assert!(
            peer.commands.try_recv().is_err(),
            "a query is answered exactly once"
        );
        drop(handle);
    }

    #[test]
    fn stream_canonical_program_status_drives_session_meta_by_priority() {
        let (handle, peer) =
            spawn_stream(60, 10, 500, "program-status".to_string()).expect("spawn stream");
        handle.set_agent(Some(AgentRef::new(
            "claude",
            "Claude Code",
            "claude",
            "#d97757",
        )));
        assert!(
            wait_for_agent(&handle, Some("claude"), Duration::from_secs(2)),
            "the agent was not attributed"
        );

        // A manifest idle screen is the baseline.
        peer.output("\x1b[2J\x1b[H──────────\r\n❯ \r\n──────────".as_bytes());
        wait_for_meta(&handle, "manifest idle", Duration::from_secs(2), |meta| {
            meta.status == SessionStatus::Idle
                && meta.diagnostics.reason == cob_agent::StatusReason::ScreenManifest
        });

        // A canonical report wins over the manifest for the attributed agent.
        peer.output(b"\x1b]7501;state=working:progress=40:app=codex\x1b\\");
        let meta = wait_for_meta(
            &handle,
            "canonical working",
            Duration::from_secs(2),
            |meta| {
                meta.status == SessionStatus::Working
                    && meta.diagnostics.reason == cob_agent::StatusReason::ProgramStatus
            },
        );
        assert_eq!(meta.program_status.len(), 1);
        assert_eq!(meta.program_status[0].record.progress, Some(40));
        assert_eq!(meta.program_status[0].record.app.as_deref(), Some("codex"));
        assert!(meta.diagnostics.integration.is_none());

        // A blocked canonical record exposes a pending interaction.
        peer.output(
            b"\x1b]7501;state=blocked:kind=permission:app=codex:msg=QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/\x1b\\",
        );
        let meta = wait_for_meta(
            &handle,
            "canonical blocked",
            Duration::from_secs(2),
            |meta| meta.status == SessionStatus::Blocked && meta.pending_interactions.len() == 1,
        );
        assert_eq!(
            meta.diagnostics.reason,
            cob_agent::StatusReason::ProgramStatus
        );
        assert_eq!(meta.pending_interactions[0].id, "");
        assert_eq!(
            meta.pending_interactions[0].kind,
            Some(cob_agent::Kind::Permission)
        );
        assert_eq!(meta.pending_interactions[0].app.as_deref(), Some("codex"));

        // A visible approval UI overrides a non-blocked canonical report.
        peer.output(
            b"\x1b[2J\x1b[HDo you want to proceed?\r\n\xe2\x9d\xaf 1. Yes\r\n  2. No\r\nEsc to cancel",
        );
        wait_for_meta(&handle, "visible blocker", Duration::from_secs(2), |meta| {
            meta.diagnostics.visible_blocker
        });
        peer.output(b"\x1b]7501;state=working\x1b\\");
        let meta = wait_for_meta(
            &handle,
            "visible blocker over canonical",
            Duration::from_secs(2),
            |meta| meta.diagnostics.reason == cob_agent::StatusReason::VisibleBlocker,
        );
        assert_eq!(meta.status, SessionStatus::Blocked);
        assert_eq!(
            meta.diagnostics
                .program_status
                .as_ref()
                .map(|record| record.record.state),
            Some(cob_agent::ProgramState::Working)
        );

        // Once the dialog is gone, the canonical report wins again.
        peer.output("\x1b[2J\x1b[H──────────\r\n❯ \r\n──────────".as_bytes());
        wait_for_meta(
            &handle,
            "canonical working after blocker",
            Duration::from_secs(2),
            |meta| {
                meta.status == SessionStatus::Working
                    && meta.diagnostics.reason == cob_agent::StatusReason::ProgramStatus
            },
        );

        // `done` publishes finished_unread; mark_seen clears latch and record.
        peer.output(b"\x1b]7501;state=done\x1b\\");
        wait_for_meta(&handle, "canonical done", Duration::from_secs(2), |meta| {
            meta.status == SessionStatus::Idle
                && meta.finished_unread
                && meta.diagnostics.reason == cob_agent::StatusReason::ProgramStatus
        });
        handle.mark_seen();
        let meta = wait_for_meta(&handle, "mark seen", Duration::from_secs(2), |meta| {
            !meta.finished_unread && meta.program_status.is_empty()
        });
        assert!(meta.pending_interactions.is_empty());
    }

    #[test]
    fn pointer_reports_do_not_restart_an_idle_agent_turn() {
        let (handle, mut peer) =
            spawn_stream(60, 10, 500, "pointer-idle".to_string()).expect("spawn stream");
        handle.set_agent(Some(AgentRef::new(
            "claude",
            "Claude Code",
            "claude",
            "#d97757",
        )));
        peer.output("\x1b[2J\x1b[H──────────\r\n❯ \r\n──────────".as_bytes());
        assert!(
            wait_for_status(&handle, SessionStatus::Idle, Duration::from_secs(2)),
            "idle prompt was not detected"
        );
        let idle_since = handle.meta().status_since_ms;

        let report = b"\x1b[<35;5;3M";
        handle.write_pointer(report);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match peer.commands.try_recv() {
                Ok(StreamCommand::Write(bytes)) => {
                    assert_eq!(bytes, report);
                    break;
                }
                Ok(other) => panic!("unexpected stream command: {other:?}"),
                Err(_) => assert!(
                    Instant::now() < deadline,
                    "pointer report never reached the transport"
                ),
            }
            thread::sleep(Duration::from_millis(5));
        }

        // The actor must not pass briefly through Working on the way back to
        // the same idle screen, because that metadata edge starts the 900 ms
        // indicator animation in every session and tab row.
        thread::sleep(Duration::from_millis(30));
        let meta = handle.meta();
        assert_eq!(meta.status, SessionStatus::Idle);
        assert_eq!(meta.status_since_ms, idle_since);
    }

    #[test]
    fn a_typed_agent_command_does_not_create_an_agent() {
        let (handle, _peer) =
            spawn_stream(80, 10, 500, "typed-agent".to_string()).expect("spawn stream");
        handle.write(b"claude\r");
        thread::sleep(Duration::from_millis(300));
        assert!(
            handle.meta.lock().agent.is_none(),
            "a typed command must not create an agent by itself"
        );
    }

    #[test]
    fn the_process_probe_is_the_only_attribution_source() {
        let (handle, _peer) =
            spawn_stream(80, 10, 500, "probe-agent".to_string()).expect("spawn stream");
        handle.set_agent_from_process(Some(AgentRef::new(
            "claude",
            "Claude Code",
            "claude",
            "#d97757",
        )));
        assert!(wait_for_agent(
            &handle,
            Some("claude"),
            Duration::from_secs(2)
        ));
        assert_eq!(
            handle.meta.lock().agent_source,
            Some(AgentSource::Process),
            "the process must be the attributed source"
        );

        // A positive "no agent" probe clears the badge.
        handle.set_agent_from_process(None);
        assert!(wait_for_agent(&handle, None, Duration::from_secs(2)));
    }

    #[test]
    fn stream_resize_keeps_output_ordered_and_updates_dimensions() {
        let (handle, peer) =
            spawn_stream(20, 6, 1000, "resize-test".to_string()).expect("spawn stream");
        peer.output(b"FIRST");
        assert!(wait_for_text(&handle, "FIRST", Duration::from_secs(1)));

        // A real PTY resize goes through the same ordered queue as output.
        handle.resize(10, 6);
        wait_for_size(&handle, 10, 6);
        peer.output(b"\r\nSECOND");
        assert!(wait_for_text(&handle, "SECOND", Duration::from_secs(1)));

        let frame = wait_for_size(&handle, 10, 6);
        assert_eq!(frame.visible_text().matches("FIRST").count(), 1);
        assert_eq!(frame.visible_text().matches("SECOND").count(), 1);
    }

    #[test]
    fn rapid_resizes_coalesce_and_sync_the_pty_only_once() {
        let (handle, mut peer) = spawn_stream(40, 10, 1000, "coalesce".to_string()).expect("spawn");
        // A drag-style burst: many sizes in quick succession, then silence.
        handle.resize(12, 8);
        handle.resize(24, 9);
        handle.resize(30, 7);
        handle.resize(66, 12);
        wait_for_size(&handle, 66, 12);

        // No backend resize may arrive during the settle window.
        thread::sleep(Duration::from_millis(60));
        assert!(
            peer.commands.try_recv().is_err(),
            "pty resize arrived during the settle window"
        );

        // Then exactly one, with the final size.
        let resize = recv_resize(&mut peer, "pty resize never arrived");
        assert_eq!(resize, (66, 12));
        assert!(
            peer.commands.try_recv().is_err(),
            "more than one pty resize was sent"
        );
    }

    #[test]
    fn the_initial_layout_reaches_the_pty_without_waiting_for_settle() {
        let (handle, mut peer) =
            spawn_stream(120, 32, 1000, "initial-size".to_string()).expect("spawn");

        handle.resize_initial(73, 19);
        // If resize_initial fell back to the ordinary settle path, this hold
        // would overtake the delayed sync and the resize would time out.
        handle.hold_pty(true);

        assert_eq!(
            recv_resize(&mut peer, "initial pty resize never arrived"),
            (73, 19)
        );
    }

    #[test]
    fn hold_pty_pauses_sync_until_release() {
        let (handle, mut peer) = spawn_stream(40, 10, 1000, "hold".to_string()).expect("spawn");
        // Hold before the resize lands so no flush can race the hold.
        handle.hold_pty(true);
        handle.resize(25, 9);
        wait_for_size(&handle, 25, 9);

        thread::sleep(Duration::from_millis(400));
        assert!(
            peer.commands.try_recv().is_err(),
            "a pty sync escaped the hold"
        );

        handle.hold_pty(false);
        let resize = recv_resize(&mut peer, "releasing the hold did not flush the pty size");
        assert_eq!(resize, (25, 9));
    }

    #[test]
    fn hold_resize_applies_only_the_final_grid_size() {
        let (handle, peer) = spawn_stream(40, 10, 1000, "hold-resize".to_string()).expect("spawn");
        for line in 0..20 {
            peer.output(format!("line-{line:02}\r\n").as_bytes());
        }
        assert!(wait_for_text(&handle, "line-19", Duration::from_secs(2)));

        handle.hold_resize(true);
        handle.resize(30, 8);
        handle.resize(20, 6);
        // Commands are handled in order. A scroll queued behind the resizes is
        // only visible after those resizes were consumed, so this frame proves
        // the assertion below cannot pass on the pre-command frame.
        handle.scroll(1);
        let deadline = Instant::now() + Duration::from_secs(2);
        let held = loop {
            if let Some(frame) = handle.frames().peek()
                && frame.display_offset > 0
            {
                break frame;
            }
            assert!(
                Instant::now() < deadline,
                "the actor never processed the queued scroll"
            );
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            (held.cols, held.rows),
            (40, 10),
            "the grid reflowed during the drag"
        );

        handle.scroll_to_bottom();
        handle.hold_resize(false);
        wait_for_size(&handle, 20, 6);
    }

    #[test]
    fn hold_resize_survives_a_long_drag() {
        let (handle, _peer) = spawn_stream(40, 10, 1000, "hold-long".to_string()).expect("spawn");
        handle.hold_resize(true);

        // Keep moving for longer than the inactivity timeout: every Resize is
        // a heartbeat, so the hold must not expire mid-gesture.
        let started = Instant::now();
        let mut step = 0;
        while started.elapsed() < HOLD_TIMEOUT + Duration::from_millis(300) {
            handle.resize(if step % 2 == 0 { 30 } else { 20 }, 7);
            step += 1;
            thread::sleep(Duration::from_millis(150));
        }

        let held = handle.frames().peek().expect("held frame");
        assert_eq!(
            (held.cols, held.rows),
            (40, 10),
            "the hold expired during a moving drag"
        );

        handle.resize(20, 7);
        handle.hold_resize(false);
        wait_for_size(&handle, 20, 7);
    }

    #[test]
    fn hold_resize_releases_itself_after_the_timeout() {
        let (handle, _peer) =
            spawn_stream(40, 10, 1000, "hold-timeout".to_string()).expect("spawn");
        handle.hold_resize(true);
        handle.resize(30, 8);

        // No explicit release: a lost mouse-up must not freeze the pane at the
        // pre-drag size forever.
        thread::sleep(HOLD_TIMEOUT + Duration::from_millis(500));
        wait_for_size(&handle, 30, 8);
    }

    #[test]
    fn settled_pty_size_is_clamped_to_a_usable_minimum_width() {
        let (handle, mut peer) = spawn_stream(40, 10, 1000, "min".to_string()).expect("spawn");
        handle.resize(5, 20);
        wait_for_size(&handle, 5, 20);

        let resize = recv_resize(&mut peer, "clamped pty resize never arrived");
        assert_eq!(resize, (PTY_MIN_COLS, 20));
    }

    /// Wait for the next `StreamCommand::Resize` on the stream peer.
    fn recv_resize(peer: &mut StreamPeer, timeout_message: &str) -> (u16, u16) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match peer.commands.try_recv() {
                Ok(StreamCommand::Resize(cols, rows)) => return (cols, rows),
                Ok(other) => panic!("unexpected command: {other:?}"),
                Err(_) if Instant::now() >= deadline => panic!("{timeout_message}"),
                Err(_) => thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    #[test]
    fn synchronized_output_publishes_only_complete_updates() {
        let (handle, peer) =
            spawn_stream(30, 4, 200, "sync-test".to_string()).expect("spawn stream");
        peer.output(b"\x1b[?2026hHELLO");

        // The block is in vte's sync buffer, so no frame may show it yet.
        thread::sleep(Duration::from_millis(80));
        let text = handle.frames.peek().expect("initial frame").visible_text();
        assert!(
            !text.contains("HELLO"),
            "partial synchronized update reached a frame:\n{text}"
        );

        peer.output(b" WORLD\x1b[?2026l");
        assert!(
            wait_for_text(&handle, "HELLO WORLD", Duration::from_secs(2)),
            "frame was not published when the update completed"
        );
        let text = handle.frames.peek().unwrap().visible_text();
        assert!(
            !text.contains("2026"),
            "mode bytes reached the grid:\n{text}"
        );
    }

    #[test]
    fn stalled_synchronized_update_is_flushed() {
        let (handle, peer) =
            spawn_stream(30, 4, 200, "sync-timeout".to_string()).expect("spawn stream");
        // The program enables the mode and never disables it again. vte's
        // deadline is 150 ms; the actor tick must enforce it.
        peer.output(b"\x1b[?2026hSTUCK");
        assert!(
            wait_for_text(&handle, "STUCK", Duration::from_secs(2)),
            "a stalled synchronized update kept the pane frozen"
        );
    }

    /// Mirrors the probe in the PowerShell init script: a normal desktop can
    /// write PSReadLine's `%APPDATA%` directory, a sandboxed launch cannot.
    #[cfg(windows)]
    fn appdata_history_writable() -> bool {
        let Some(appdata) = std::env::var_os("APPDATA") else {
            return true;
        };
        let dir = PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("PowerShell")
            .join("PSReadLine");
        if std::fs::create_dir_all(&dir).is_err() {
            return false;
        }
        let probe = dir.join(format!(".{}-probe-{}", cob_brand::SLUG, std::process::id()));
        let writable = std::fs::write(&probe, b"").is_ok();
        let _ = std::fs::remove_file(probe);
        writable
    }

    #[cfg(windows)]
    #[test]
    fn powershell_uses_readline_chords_and_a_writable_history() {
        // The app passes the same variable; its state directory is writable
        // even when `%APPDATA%` (PSReadLine's default) is denied.
        let state = std::env::current_dir()
            .unwrap()
            .join("target")
            .join("psreadline-test");
        let _ = std::fs::remove_dir_all(&state);
        let config = SessionConfig {
            cols: 200,
            rows: 30,
            scrollback: 2_000,
            env: vec![(
                cob_brand::STATE_DIR_ENV.to_string(),
                state.display().to_string(),
            )],
            ..SessionConfig::default()
        };
        let handle = spawn_local(config).expect("spawn");
        assert!(
            wait_for_text(&handle, "PS ", Duration::from_secs(15)),
            "PowerShell prompt did not appear"
        );

        handle.write(b"echo AAA");
        thread::sleep(Duration::from_millis(250));
        handle.write(b"\x15"); // Ctrl+U: kill the whole input line
        thread::sleep(Duration::from_millis(250));
        handle.write(b"echo BBB\r");
        assert!(
            wait_for_text(&handle, "BBB", Duration::from_secs(5)),
            "Ctrl+U test command did not run"
        );
        let text = handle.frames.peek().unwrap().visible_text();
        assert!(
            !text.contains("AAAecho"),
            "Ctrl+U did not clear the line:\n{text}"
        );

        handle.write(b"echo TARGET");
        thread::sleep(Duration::from_millis(250));
        handle.write(b"\x01"); // Ctrl+A: beginning of line
        handle.write(b"\x0b"); // Ctrl+K: kill to end of line
        thread::sleep(Duration::from_millis(250));
        handle.write(b"echo KEPT\r");
        assert!(
            wait_for_text(&handle, "KEPT", Duration::from_secs(5)),
            "Ctrl+A/Ctrl+K test command did not run"
        );
        thread::sleep(Duration::from_millis(400));
        handle.write(b"(Get-PSReadLineOption).HistorySavePath\r");
        assert!(
            wait_for_text(&handle, "ConsoleHost_history", Duration::from_secs(5)),
            "history path did not print"
        );
        let text = handle.frames.peek().unwrap().visible_text();
        assert!(
            !text.contains("TARGET"),
            "Ctrl+A/Ctrl+K did not replace the line:\n{text}"
        );
        assert!(
            !text.contains("Access is denied") && !text.contains("访问被拒绝"),
            "PSReadLine reported a history permission error:\n{text}"
        );
        if !appdata_history_writable() {
            let expected = state.join("psreadline").join("ConsoleHost_history.txt");
            assert!(
                text.contains(&expected.display().to_string()),
                "PSReadLine did not move history to {:?}:\n{text}",
                expected
            );
            let deadline = Instant::now() + Duration::from_secs(3);
            while !expected.exists() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(50));
            }
            assert!(expected.exists(), "PSReadLine did not write {:?}", expected);
        }
    }

    fn wait_for_agent(handle: &SessionHandle, id: Option<&str>, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let current = handle
                .meta
                .lock()
                .agent
                .as_ref()
                .map(|agent| agent.id.clone());
            if current.as_deref() == id {
                return true;
            }
            thread::sleep(Duration::from_millis(25));
        }
        false
    }

    /// An agent launched by path is invisible to command recognition; only the
    /// live process tree can attribute it.
    #[cfg(windows)]
    #[test]
    fn local_session_attributes_an_agent_from_the_process_tree() {
        let dir = std::env::current_dir()
            .unwrap()
            .join("target")
            .join("tmp")
            .join(format!("proc-test-session-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create test dir");
        let system = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let fake_agent = dir.join("claude.exe");
        std::fs::copy(
            std::path::Path::new(&system)
                .join("System32")
                .join("cmd.exe"),
            &fake_agent,
        )
        .expect("copy cmd.exe");

        let handle = spawn_local(SessionConfig {
            program: Some("powershell.exe".to_string()),
            args: vec!["-NoLogo".to_string(), "-NoProfile".to_string()],
            cols: 100,
            rows: 30,
            ..SessionConfig::default()
        })
        .expect("spawn");
        assert!(
            wait_for_text(&handle, "PS ", Duration::from_secs(15)),
            "PowerShell prompt did not appear"
        );

        handle.write(format!(
            "& '{}' /c ping -n 8 127.0.0.1\r",
            fake_agent.display()
        ));
        assert!(
            wait_for_agent(&handle, Some("claude"), Duration::from_secs(6)),
            "the process tree did not attribute the agent"
        );
        assert_eq!(
            handle.meta.lock().agent_source,
            Some(AgentSource::Process),
            "the agent must come from the process tree, not the typed line"
        );

        // A command recognized from typed input must not win over the process
        // that is actually running; the next scan reasserts it. The watcher may
        // overwrite the typed agent within the same poll window, so retry until
        // the intermediate state is observed.
        let codex = AgentRef::new("codex", "Codex", "codex", "#9ae6b4");
        let mut observed_codex = false;
        for _ in 0..10 {
            handle.set_agent(Some(codex.clone()));
            let deadline = Instant::now() + Duration::from_millis(150);
            while Instant::now() < deadline {
                if handle
                    .meta
                    .lock()
                    .agent
                    .as_ref()
                    .is_some_and(|agent| agent.id == "codex")
                {
                    observed_codex = true;
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            if observed_codex {
                break;
            }
        }
        assert!(observed_codex, "the typed agent was never applied");
        assert!(
            wait_for_agent(&handle, Some("claude"), Duration::from_secs(4)),
            "the process tree did not reassert the running agent"
        );

        assert!(
            wait_for_agent(&handle, None, Duration::from_secs(15)),
            "the agent badge survived the process exit"
        );
        handle.kill();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn conpty_resize_updates_dimensions_and_keeps_the_prompt() {
        let handle = spawn_local(SessionConfig {
            cols: 60,
            rows: 12,
            ..SessionConfig::default()
        })
        .expect("spawn");
        assert!(
            wait_for_text(&handle, "PS ", Duration::from_secs(15)),
            "PowerShell prompt did not appear"
        );

        handle.resize(12, 8);
        let baseline = wait_for_size(&handle, 12, 8);
        // Let ConPTY deliver SIGWINCH and PowerShell repaint the active
        // prompt. Wait for the frames to settle (at least 700 ms, then 200 ms
        // without a new frame) instead of sampling once after a fixed sleep:
        // the settle repair publishes a frame when it moves the prompt back,
        // and a dropped repair leaves the wrapped tail stable.
        let started = Instant::now();
        let mut last_generation = baseline.generation;
        let mut quiet_since = Instant::now();
        let deadline = started + Duration::from_secs(5);
        loop {
            if let Some(frame) = handle.frames.peek()
                && frame.generation != last_generation
            {
                last_generation = frame.generation;
                quiet_since = Instant::now();
            }
            if started.elapsed() >= Duration::from_millis(700)
                && quiet_since.elapsed() >= Duration::from_millis(200)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the ConPTY repaint never settled:\n{}",
                handle
                    .frames
                    .peek()
                    .map(|frame| frame.visible_text())
                    .unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(10));
        }
        let frame = wait_for_size(&handle, 12, 8);
        // The pane is narrower than `PTY_MIN_COLS`, so ConPTY keeps a
        // 20-column buffer and repaints 20 columns into a 12-column grid: the
        // prompt wraps. Whether the extra rows scroll its start into scrollback
        // depends on how much content the shell had on screen -- a clean prompt
        // sitting at the top merely re-wraps in place -- so the outcome differs
        // between machines and shells. libghostty-vt 1.0.1 exposes no grid
        // surgery, so it must guarantee that the start is not lost: it is
        // either still the first visible line, or it is in scrollback and
        // scrolling up shows it.
        if !first_visible_content(&frame).is_some_and(|line| line.starts_with("PS ")) {
            assert!(
                frame.history_size > 0,
                "the wrapped prompt start is neither visible nor in scrollback:\n{}",
                frame.visible_text()
            );
            handle.scroll(8);
            assert!(
                wait_for_text(&handle, "PS ", Duration::from_secs(3)),
                "the prompt start was lost, not just scrolled out:\n{}",
                handle
                    .frames
                    .peek()
                    .map(|frame| frame.visible_text())
                    .unwrap_or_default()
            );
            handle.scroll_to_bottom();
        }

        handle.resize(70, 14);
        wait_for_size(&handle, 70, 14);
        assert!(
            wait_for_text(&handle, "PS ", Duration::from_secs(5)),
            "prompt disappeared after growing the ConPTY"
        );
    }

    #[cfg(windows)]
    #[test]
    fn powershell_moves_by_word_with_ctrl_arrows() {
        use cob_term_core::{Key, Modifiers, encode_key};

        let handle = spawn_local(SessionConfig {
            cols: 100,
            rows: 30,
            ..SessionConfig::default()
        })
        .expect("spawn");
        assert!(
            wait_for_text(&handle, "PS ", Duration::from_secs(15)),
            "PowerShell prompt did not appear"
        );

        // The pane sends the standard xterm Ctrl+Left sequence; PSReadLine is
        // configured to map it to BackwardWord, so typing X inserts at the
        // start of the last word instead of appending.
        let send_ctrl_arrow = |key| {
            let modes = handle
                .frames
                .peek()
                .map(|frame| frame.modes)
                .unwrap_or_default();
            if let Some(bytes) = encode_key(key, Modifiers::ctrl(), modes) {
                handle.write(bytes);
            }
        };

        handle.write(b"echo abc def");
        thread::sleep(Duration::from_millis(300));
        send_ctrl_arrow(Key::Left);
        thread::sleep(Duration::from_millis(150));
        handle.write(b"X\r");
        assert!(
            wait_for_text(&handle, "abc Xdef", Duration::from_secs(5)),
            "Ctrl+Left did not move the caret by word"
        );

        handle.write(b"echo abc def");
        thread::sleep(Duration::from_millis(300));
        send_ctrl_arrow(Key::Left);
        thread::sleep(Duration::from_millis(150));
        send_ctrl_arrow(Key::Right);
        thread::sleep(Duration::from_millis(150));
        handle.write(b"X\r");
        assert!(
            wait_for_text(&handle, "abc defX", Duration::from_secs(5)),
            "Ctrl+Right did not move the caret by word"
        );

        // Word motion follows PSReadLine's delimiters, so punctuation ends a
        // word just like a space does.
        handle.write(b"echo abc-def");
        thread::sleep(Duration::from_millis(300));
        send_ctrl_arrow(Key::Left);
        thread::sleep(Duration::from_millis(150));
        handle.write(b"X\r");
        assert!(
            wait_for_text(&handle, "abc-Xdef", Duration::from_secs(5)),
            "Ctrl+Left did not treat punctuation as a word boundary"
        );

        // A CJK run is a word; the space before it is the boundary.
        handle.write("echo 中文 测试".as_bytes());
        thread::sleep(Duration::from_millis(300));
        send_ctrl_arrow(Key::Left);
        thread::sleep(Duration::from_millis(150));
        handle.write(b"X\r");
        assert!(
            wait_for_text(&handle, "中文 X测试", Duration::from_secs(5)),
            "Ctrl+Left did not stop at the CJK word boundary"
        );
    }

    /// A `cd` inside the pane must reach [`SessionHandle::current_dir`].
    ///
    /// cmd.exe and POSIX shells update their process cwd themselves; both
    /// PowerShell editions keep their location in the runspace instead, so the
    /// injected prompt reports it over `OSC 9;9` and the actor scans it out of
    /// the output stream.
    #[cfg(windows)]
    #[test]
    fn the_shell_reports_the_directory_it_changed_into() {
        let handle = spawn_local(SessionConfig {
            cols: 100,
            rows: 30,
            ..SessionConfig::default()
        })
        .expect("spawn");
        assert!(
            wait_for_text(&handle, "PS ", Duration::from_secs(15)),
            "the shell prompt did not appear"
        );

        // Use a directory the session was not started in: a stale spawn
        // directory must not satisfy the assertion.
        let target = std::env::temp_dir();
        let expected = std::fs::canonicalize(&target).expect("canonical temp dir");
        let text = target.display().to_string();
        handle.write(format!("cd \"{text}\"\r").as_bytes());

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let actual = handle.current_dir();
            if actual
                .as_deref()
                .and_then(|path| std::fs::canonicalize(path).ok())
                .as_deref()
                == Some(expected.as_path())
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "current_dir did not follow the shell's cd to {text}: {actual:?}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn spawns_a_local_shell_and_reads_output() {
        #[cfg(windows)]
        let config = SessionConfig {
            program: Some("cmd.exe".to_string()),
            args: vec![
                "/c".to_string(),
                "echo cobdeck-ok & ping -n 2 127.0.0.1 >nul".to_string(),
            ],
            ..SessionConfig::default()
        };
        #[cfg(not(windows))]
        let config = SessionConfig {
            program: Some("/bin/sh".to_string()),
            args: vec!["-c".to_string(), "echo cobdeck-ok".to_string()],
            ..SessionConfig::default()
        };

        let handle = spawn_local(config).expect("spawn");
        let arrived = wait_for_text(&handle, "cobdeck-ok", Duration::from_secs(10));
        if !arrived {
            if let Some(frame) = handle.frames.peek() {
                eprintln!("last frame:\n{}", frame.visible_text());
            } else {
                eprintln!("no frame at all");
            }
            while let Ok(event) = handle.events.try_recv() {
                eprintln!("event: {event:?}");
            }
        }
        assert!(arrived, "session output did not arrive");
    }

    #[cfg(windows)]
    #[test]
    fn close_probe_sees_a_running_script_child() {
        let handle = spawn_local(SessionConfig {
            program: Some("cmd.exe".to_string()),
            args: vec!["/c".to_string(), "ping -n 8 127.0.0.1 >nul".to_string()],
            ..SessionConfig::default()
        })
        .expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let activity = handle.refresh_process_activity();
            if activity.is_running() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the close probe never saw cmd.exe's ping child"
            );
            thread::sleep(Duration::from_millis(25));
        }
        handle.kill();
    }

    #[cfg(windows)]
    #[test]
    fn killing_a_local_session_terminates_its_descendants() {
        let handle = spawn_local(SessionConfig {
            program: Some("cmd.exe".to_string()),
            args: vec!["/c".to_string(), "ping -n 30 127.0.0.1 >nul".to_string()],
            ..SessionConfig::default()
        })
        .expect("spawn");
        let shell_pid = handle.shell_pid().expect("local shell pid");

        let deadline = Instant::now() + Duration::from_secs(5);
        let descendants = loop {
            let descendants = crate::process::descendants_for_test(shell_pid);
            if !descendants.is_empty() {
                break descendants;
            }
            assert!(
                Instant::now() < deadline,
                "the session never started a descendant process"
            );
            thread::sleep(Duration::from_millis(25));
        };

        handle.kill();
        let deadline = Instant::now() + Duration::from_secs(5);
        while descendants
            .iter()
            .any(|pid| crate::process::process_exists_for_test(*pid))
        {
            assert!(
                Instant::now() < deadline,
                "killing the shell left descendants alive: {descendants:?}"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    #[cfg(windows)]
    #[test]
    fn close_probe_does_not_treat_an_idle_shell_as_work() {
        let handle = spawn_local(SessionConfig {
            program: Some("cmd.exe".to_string()),
            ..SessionConfig::default()
        })
        .expect("spawn");
        assert!(
            wait_for_text(&handle, ">", Duration::from_secs(10)),
            "cmd.exe prompt did not appear"
        );
        let activity = handle.refresh_process_activity();
        assert!(
            activity.observed && !activity.is_running(),
            "an idle shell was reported as running work: {activity:?}"
        );
        handle.kill();
    }

    #[test]
    fn frame_interval_is_clamped_to_a_usable_range() {
        assert_eq!(
            clamp_frame_interval(Duration::ZERO),
            Duration::from_millis(4)
        );
        assert_eq!(
            clamp_frame_interval(Duration::from_secs(10)),
            Duration::from_millis(250)
        );
        assert_eq!(
            clamp_frame_interval(Duration::from_millis(33)),
            Duration::from_millis(33)
        );
    }

    #[test]
    fn the_screen_poll_follows_the_frame_interval() {
        // Hardware: the 8 ms frame interval keeps the original 100 ms poll.
        assert_eq!(
            screen_poll_for(Duration::from_millis(8)),
            Duration::from_millis(100)
        );
        // Software: ~200 ms, so the viewport read does not compete with a
        // 33 ms rasterizer.
        assert_eq!(
            screen_poll_for(Duration::from_millis(33)),
            Duration::from_millis(198)
        );
        // A clamped maximum interval does not push the poll past 250 ms.
        assert_eq!(
            screen_poll_for(Duration::from_millis(250)),
            Duration::from_millis(250)
        );
    }
}
