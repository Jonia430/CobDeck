//! The per-session actor. All terminal mutations happen here.

use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use crossbeam_channel::{Receiver as CbReceiver, Sender as CbSender, select};
use parking_lot::Mutex;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

use cob_term::{Frame, Terminal, encode_paste};

use cob_agent::{
    AgentRef, AgentSource, LineEditor, MetaChange, RegistryAgent, SessionMeta, StatusTracker,
    is_agent_exit, recognize_command, resolve_registry,
};

use crate::SessionConfig;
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
    Exited { code: Option<i32> },
    Error(String),
    Title(String),
    Clipboard(String),
    Bell,
    Meta(SessionMeta),
}

/// Latest-wins frame slot plus a one-shot wake. Intermediate frames are
/// intentionally dropped: only the newest complete picture matters.
#[derive(Clone)]
pub struct FrameSink {
    latest: Arc<Mutex<Option<Arc<Frame>>>>,
    wake: Sender<()>,
}

impl FrameSink {
    fn new() -> (Self, Receiver<()>) {
        let (wake, rx) = async_channel::bounded(1);
        (
            Self {
                latest: Arc::new(Mutex::new(None)),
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

    fn publish(&self, frame: Arc<Frame>) {
        *self.latest.lock() = Some(frame);
        let _ = self.wake.try_send(());
    }
}

/// The UI-facing handle. Dropping it terminates the session.
pub struct SessionHandle {
    pub id: SessionId,
    pub label: String,
    pub kind: SessionKind,
    pub frames: FrameSink,
    pub wake: Receiver<()>,
    pub events: Receiver<SessionEvent>,
    pub meta: Arc<Mutex<SessionMeta>>,
    cmd: CbSender<Command>,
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
    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.cmd.send(Command::Write(bytes.into()));
    }

    pub fn paste(&self, text: impl Into<String>) {
        let _ = self.cmd.send(Command::Paste(text.into()));
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.cmd.send(Command::Resize { cols, rows });
    }

    pub fn scroll(&self, delta: i32) {
        let _ = self.cmd.send(Command::Scroll(delta));
    }

    pub fn scroll_to_bottom(&self) {
        let _ = self.cmd.send(Command::ScrollToBottom);
    }

    pub fn focus(&self, focused: bool) {
        let _ = self.cmd.send(Command::Focus(focused));
    }

    pub fn kill(&self) {
        let _ = self.cmd.send(Command::Kill);
    }

    pub fn meta(&self) -> SessionMeta {
        self.meta.lock().clone()
    }

    pub fn set_agent(&self, agent: Option<AgentRef>) {
        let _ = self.cmd.send(Command::SetAgent(agent));
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        let _ = self.cmd.send(Command::Kill);
    }
}

enum Command {
    Write(Vec<u8>),
    Paste(String),
    Resize { cols: u16, rows: u16 },
    Scroll(i32),
    ScrollToBottom,
    Focus(bool),
    SetAgent(Option<AgentRef>),
    Kill,
}

/// Bytes and lifecycle events from a transport (local PTY reader or SSH).
#[derive(Debug)]
pub enum Feed {
    Bytes(Vec<u8>),
    Eof,
    Exit(Option<i32>),
    Error(String),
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
    pub commands: tokio::sync::mpsc::UnboundedReceiver<StreamCommand>,
}

impl StreamPeer {
    pub fn output(&self, bytes: &[u8]) {
        let _ = self.feed.send(Feed::Bytes(bytes.to_vec()));
    }

    pub fn exit(&self, code: Option<i32>) {
        let _ = self.feed.send(Feed::Exit(code));
    }

    pub fn error(&self, message: impl Into<String>) {
        let _ = self.feed.send(Feed::Error(message.into()));
    }
}

trait Backend: Send {
    fn write(&mut self, bytes: &[u8]) -> anyhow::Result<()>;
    fn resize(&mut self, cols: u16, rows: u16) -> anyhow::Result<()>;
    fn close(&mut self);
}

struct LocalBackend {
    writer: Box<dyn Write + Send>,
    master: Box<dyn MasterPty + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

impl Backend for LocalBackend {
    fn write(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()?;
        Ok(())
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
        let _ = self.killer.kill();
    }
}

struct StreamBackend {
    commands: tokio::sync::mpsc::UnboundedSender<StreamCommand>,
}

impl Backend for StreamBackend {
    fn write(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        self.commands
            .send(StreamCommand::Write(bytes.to_vec()))
            .map_err(|_| anyhow::anyhow!("ssh transport is closed"))
    }

    fn resize(&mut self, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.commands
            .send(StreamCommand::Resize(cols, rows))
            .map_err(|_| anyhow::anyhow!("ssh transport is closed"))
    }

    fn close(&mut self) {
        let _ = self.commands.send(StreamCommand::Close);
    }
}

pub fn spawn_local(config: SessionConfig) -> anyhow::Result<SessionHandle> {
    let mut spec = shell::resolve(config.program.as_deref(), &config.args, &config.label);
    if let Some(starship) = &config.starship {
        spec = shell::with_starship(spec, starship);
    }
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
    drop(pair.slave);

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

    let (feed_tx, feed_rx) = crossbeam_channel::unbounded();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    spawn_reader(id, reader, feed_tx.clone());
    spawn_waiter(id, child, feed_tx);

    let backend: Box<dyn Backend> = Box::new(LocalBackend {
        writer,
        master,
        killer,
    });
    spawn_actor(
        cols,
        rows,
        config.scrollback,
        spec.label,
        SessionKind::Local,
        backend,
        feed_rx,
    )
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
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel();
    let (feed_tx, feed_rx) = crossbeam_channel::unbounded();
    let backend: Box<dyn Backend> = Box::new(StreamBackend {
        commands: command_tx,
    });
    let handle = spawn_actor(
        cols.max(2),
        rows.max(1),
        scrollback,
        label,
        SessionKind::Ssh,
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

fn spawn_actor(
    cols: u16,
    rows: u16,
    scrollback: usize,
    label: String,
    kind: SessionKind,
    backend: Box<dyn Backend>,
    feed_rx: CbReceiver<Feed>,
) -> anyhow::Result<SessionHandle> {
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
    let (events_tx, events_rx) = async_channel::unbounded();
    let (frames, wake) = FrameSink::new();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);

    let terminal = Terminal::new(cols, rows, scrollback);
    let tracker = StatusTracker::new(label.clone(), 0);
    let started = tracker.started_at();
    let meta = Arc::new(Mutex::new(tracker.snapshot()));
    let agent_registry = resolve_registry(&[], &[]);
    let mut actor = Actor {
        id,
        terminal,
        frames: frames.clone(),
        events: events_tx,
        backend,
        dirty: true,
        exited: false,
        last_publish: Instant::now() - Duration::from_secs(1),
        tracker,
        meta: meta.clone(),
        started,
        last_meta: Instant::now() - Duration::from_secs(1),
        line_editor: LineEditor::new(),
        agent_registry,
        auto_name: true,
    };
    actor.publish_now();

    thread::Builder::new()
        .name(format!("{}-session-{id}", cob_brand::SLUG))
        .spawn(move || actor.run(cmd_rx, feed_rx))
        .map_err(|error| anyhow::anyhow!("failed to start session thread: {error}"))?;

    Ok(SessionHandle {
        id,
        label,
        kind,
        frames,
        wake,
        events: events_rx,
        meta,
        cmd: cmd_tx,
    })
}

fn spawn_reader(id: SessionId, mut reader: Box<dyn Read + Send>, feed: CbSender<Feed>) {
    let _ = thread::Builder::new()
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
                    Err(_) => break,
                }
            }
            let _ = feed.send(Feed::Eof);
        });
}

fn spawn_waiter(
    id: SessionId,
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
    feed: CbSender<Feed>,
) {
    let _ = thread::Builder::new()
        .name(format!("{}-wait-{id}", cob_brand::SLUG))
        .spawn(move || {
            let code = child.wait().ok().map(|status| status.exit_code() as i32);
            let _ = feed.send(Feed::Exit(code));
        });
}

struct Actor {
    id: SessionId,
    terminal: Terminal,
    frames: FrameSink,
    events: Sender<SessionEvent>,
    backend: Box<dyn Backend>,
    dirty: bool,
    exited: bool,
    last_publish: Instant,
    tracker: StatusTracker,
    meta: Arc<Mutex<SessionMeta>>,
    started: Instant,
    last_meta: Instant,
    line_editor: LineEditor,
    agent_registry: Vec<RegistryAgent>,
    auto_name: bool,
}

impl Actor {
    fn run(mut self, cmd_rx: CbReceiver<Command>, feed_rx: CbReceiver<Feed>) {
        let tick = crossbeam_channel::tick(Duration::from_millis(8));
        loop {
            select! {
                recv(cmd_rx) -> message => match message {
                    Ok(command) => {
                        if !self.handle_command(command, &feed_rx) {
                            break;
                        }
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
                    if self.dirty {
                        self.publish(false);
                    }
                    let change = self.tracker.tick(self.now_ms());
                    if change.changed() {
                        self.sync_meta(change, false);
                    }
                }
            }
        }

        self.publish_now();
        self.finish(None, true);
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn sync_meta(&mut self, change: MetaChange, force: bool) {
        let snapshot = self.tracker.snapshot();
        *self.meta.lock() = snapshot.clone();
        if change.changed() || force || self.last_meta.elapsed() >= Duration::from_millis(250) {
            let _ = self.events.try_send(SessionEvent::Meta(snapshot));
            self.last_meta = Instant::now();
        }
    }

    fn handle_command(&mut self, command: Command, feed_rx: &CbReceiver<Feed>) -> bool {
        match command {
            Command::Write(bytes) => {
                let change = self.tracker.input(self.now_ms());
                self.sync_meta(change, false);
                self.write_pty(&bytes);
                for line in self.line_editor.feed(&bytes) {
                    self.handle_enter(&line);
                }
                true
            }
            Command::Paste(text) => {
                let change = self.tracker.input(self.now_ms());
                self.sync_meta(change, false);
                let bytes = encode_paste(&text, self.terminal.modes());
                self.write_pty(&bytes);
                true
            }
            Command::Resize { cols, rows } => {
                // Parse already-arrived output at the old width before
                // reflowing. This is the ordered part of the resize contract.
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
                        Ok(Feed::Eof) => {}
                        Ok(Feed::Error(message)) => {
                            self.emit_error(message);
                            pending_exit = Some(None);
                            break;
                        }
                        Err(_) => break,
                    }
                }

                if self.terminal.resize(cols, rows) {
                    if let Err(error) = self.backend.resize(cols, rows) {
                        self.emit_error(format!("resize failed: {error}"));
                    }
                }
                self.publish_now();

                if let Some(code) = pending_exit {
                    return self.finish(code, false);
                }
                true
            }
            Command::Scroll(delta) => {
                self.terminal.scroll(delta);
                self.publish_now();
                true
            }
            Command::ScrollToBottom => {
                self.terminal.scroll_to_bottom();
                self.publish_now();
                true
            }
            Command::Focus(focused) => {
                if self.terminal.modes().focus_events {
                    self.write_pty(if focused { b"\x1b[I" } else { b"\x1b[O" });
                }
                true
            }
            Command::SetAgent(agent) => {
                let change = self.tracker.set_agent(agent, None);
                self.sync_meta(change, true);
                true
            }
            Command::Kill => {
                self.backend.close();
                self.finish(None, true)
            }
        }
    }

    fn handle_feed(&mut self, feed: Feed) -> bool {
        match feed {
            Feed::Bytes(bytes) => {
                self.absorb(&bytes);
                true
            }
            Feed::Eof => true,
            Feed::Exit(code) => self.finish(code, false),
            Feed::Error(message) => {
                self.emit_error(message);
                self.finish(None, false)
            }
        }
    }

    fn handle_enter(&mut self, line: &str) {
        let mut change = MetaChange::default();
        if is_agent_exit(line) {
            change = self.tracker.set_agent(None, None);
        } else if let Some(agent) = recognize_command(line, &self.agent_registry) {
            change = self
                .tracker
                .set_agent(Some(agent.clone()), Some(AgentSource::Builtin));
            if self.auto_name {
                let renamed = self.tracker.rename(agent.name);
                change.title |= renamed.title;
            }
        }
        if change.changed() {
            self.sync_meta(change, true);
        }
    }

    fn absorb(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let output = self.terminal.feed(bytes);
        let change = self.tracker.feed(bytes, self.now_ms());
        self.sync_meta(change, false);
        if !output.pty_write.is_empty() {
            self.write_pty(&output.pty_write);
        }
        if let Some(title) = output.title {
            let _ = self.events.try_send(SessionEvent::Title(title));
        }
        for text in output.clipboard {
            let _ = self.events.try_send(SessionEvent::Clipboard(text));
        }
        if output.bell {
            let _ = self.events.try_send(SessionEvent::Bell);
        }
        self.dirty = true;
        if self.last_publish.elapsed() >= Duration::from_millis(12) {
            self.publish(false);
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
        if !self.exited {
            self.exited = true;
            let _ = self.events.try_send(SessionEvent::Exited { code });
        }
        false
    }

    fn publish(&mut self, force: bool) {
        if !force && self.last_publish.elapsed() < Duration::from_millis(8) {
            return;
        }
        self.publish_now();
    }

    fn publish_now(&mut self) {
        log::trace!("publishing frame for session {}", self.id);
        let frame = Arc::new(self.terminal.frame());
        self.frames.publish(frame);
        self.dirty = false;
        self.last_publish = Instant::now();
    }

    fn emit_error(&self, message: String) {
        log::warn!("session error: {message}");
        let _ = self.events.try_send(SessionEvent::Error(message));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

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

    #[cfg(windows)]
    #[test]
    fn powershell_moves_by_word_with_ctrl_arrows() {
        use cob_term::{Key, Modifiers, encode_key};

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
}
