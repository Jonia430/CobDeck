//! Projection sessions: the handle is driven by authoritative frames and
//! metadata from an external transport instead of a local terminal.
//!
//! A projection session has no [`cob_term_core::Terminal`], no PTY and no
//! parsing threads. The transport side owns the real terminal grid and pushes
//! complete [`Frame`] snapshots through [`ProjectionPeer::publish_frame`]; the
//! UI keeps using the ordinary [`SessionHandle`] and `TerminalView`. Input and
//! control commands from the handle are bridged in order to
//! [`ProjectionPeer::commands`].

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crossbeam_channel::Receiver as CbReceiver;

use cob_agent::{AgentRef, AgentSource, SessionMeta};
use cob_term_core::{Frame, GridRange, Palette};
use parking_lot::Mutex;

use crate::actor::{
    Command, FrameSink, ProjectionWiring, SearchSnapshot, SessionEvent, SessionHandle,
};

/// Bounded queue between the projection relay and the transport side. The
/// relay blocks when the transport falls behind, which propagates backpressure
/// to the UI through the handle's own bounded command queue.
const PROJECTION_COMMAND_CAPACITY: usize = 256;

/// A control command from the UI's [`SessionHandle`], addressed to the
/// transport that owns the terminal.
#[derive(Debug)]
pub enum ProjectionCommand {
    Write(Vec<u8>),
    WritePointer(Vec<u8>),
    WriteText(String),
    Paste(String),
    Resize {
        cols: u16,
        rows: u16,
        immediate: bool,
    },
    HoldPty(bool),
    HoldResize(bool),
    SetCellSize {
        width: u16,
        height: u16,
    },
    Scroll(i32),
    ScrollToBottom,
    ScrollTo(usize),
    Search {
        query: String,
        limit: usize,
    },
    CopyRange(GridRange),
    Focus(bool),
    SetAgent {
        agent: Option<AgentRef>,
        source: Option<AgentSource>,
    },
    MarkSeen,
    SetPalette(Palette),
    SetLineTimestamps(bool),
    SetFrameInterval(Duration),
    SetVisible(bool),
    Kill,
}

impl From<Command> for ProjectionCommand {
    fn from(command: Command) -> Self {
        match command {
            Command::Write(bytes) => Self::Write(bytes),
            Command::WritePointer(bytes) => Self::WritePointer(bytes),
            Command::WriteText(text) => Self::WriteText(text),
            Command::Paste(text) => Self::Paste(text),
            Command::Resize {
                cols,
                rows,
                immediate,
            } => Self::Resize {
                cols,
                rows,
                immediate,
            },
            Command::HoldPty(held) => Self::HoldPty(held),
            Command::HoldResize(held) => Self::HoldResize(held),
            Command::SetCellSize { width, height } => Self::SetCellSize { width, height },
            Command::Scroll(delta) => Self::Scroll(delta),
            Command::ScrollToBottom => Self::ScrollToBottom,
            Command::ScrollTo(offset) => Self::ScrollTo(offset),
            Command::Search { query, limit, .. } => Self::Search { query, limit },
            Command::CopyRange(range, _) => Self::CopyRange(range),
            Command::Focus(focused) => Self::Focus(focused),
            Command::SetAgent { agent, source } => Self::SetAgent { agent, source },
            Command::MarkSeen => Self::MarkSeen,
            Command::SetPalette(palette) => Self::SetPalette(palette),
            Command::SetLineTimestamps(enabled) => Self::SetLineTimestamps(enabled),
            Command::SetFrameInterval(interval) => Self::SetFrameInterval(interval),
            Command::SetVisible(visible) => Self::SetVisible(visible),
            Command::Kill => Self::Kill,
        }
    }
}

/// The transport side of a projection session.
///
/// It reads ordered control commands from `commands` and injects the
/// authoritative state the UI sees: frames via [`Self::publish_frame`],
/// metadata via [`Self::publish_meta`], search results via
/// [`Self::publish_search`], and lifecycle events via [`Self::emit_event`] /
/// [`Self::exit`]. Frames are the only grid the UI ever sees; the peer never
/// builds or mutates a terminal grid.
pub struct ProjectionPeer {
    /// Bounded queue of UI commands (capacity 256).
    pub commands: tokio::sync::mpsc::Receiver<ProjectionCommand>,
    frames: FrameSink,
    meta: Arc<Mutex<Arc<SessionMeta>>>,
    search: Arc<Mutex<SearchSnapshot>>,
    events: async_channel::Sender<SessionEvent>,
}

impl ProjectionPeer {
    /// Publish an authoritative frame (latest-wins, identical pictures
    /// suppressed). Returns whether a frame was published and the UI woken.
    pub fn publish_frame(&self, frame: Frame) -> bool {
        self.frames.publish(Arc::new(frame))
    }

    /// Initialize metadata before the first frame wakes the view. This is
    /// the attach baseline, not a separate metadata change.
    pub fn initialize_title(&self, title: String) {
        Arc::make_mut(&mut *self.meta.lock()).title = Some(title);
    }

    /// Replace the metadata snapshot and wake the UI with [`SessionEvent::Meta`].
    pub fn publish_meta(&self, meta: SessionMeta) {
        *self.meta.lock() = Arc::new(meta);
        let _ = self.events.try_send(SessionEvent::Meta);
    }

    /// Replace the scrollback search results and wake the UI with
    /// [`SessionEvent::Search`].
    pub fn publish_search(&self, snapshot: SearchSnapshot) {
        *self.search.lock() = snapshot;
        let _ = self.events.try_send(SessionEvent::Search);
    }

    /// Deliver a lifecycle event to the handle's event stream.
    pub fn emit_event(&self, event: SessionEvent) {
        let _ = self.events.try_send(event);
    }

    /// Report that the remote session exited with `code`.
    pub fn exit(&self, code: Option<i32>) {
        self.emit_event(SessionEvent::Exited { code });
    }
}

/// Start a projection session: a [`SessionHandle`] driven by an external
/// authoritative source rather than a local terminal.
///
/// No `Terminal`, PTY, reader, waiter or watcher thread is created and no
/// output bytes are parsed. The returned [`ProjectionPeer`] publishes frames
/// and metadata into the handle and receives the UI's commands in order.
pub fn spawn_projection(label: String) -> (SessionHandle, ProjectionPeer) {
    let (handle, wiring) = crate::actor::projection_handle(label);
    let id = handle.id();
    let (command_tx, command_rx) = tokio::sync::mpsc::channel(PROJECTION_COMMAND_CAPACITY);
    let ProjectionWiring {
        commands,
        frames,
        meta,
        search,
        events,
    } = wiring;
    let peer = ProjectionPeer {
        commands: command_rx,
        frames,
        meta,
        search,
        events,
    };
    if let Err(error) = thread::Builder::new()
        .name(format!("{}-projection-relay-{id}", cob_brand::SLUG))
        .spawn(move || relay(commands, command_tx))
    {
        log::warn!("failed to start projection relay for session {id}: {error}");
    }
    (handle, peer)
}

/// Bridge the handle's bounded command queue to the peer's bounded queue.
///
/// The single relay thread is what keeps ordering: commands are taken from the
/// crossbeam queue one at a time and `blocking_send` waits for the peer when
/// its queue is full, so backpressure reaches the UI and no command is dropped
/// or reordered. When the handle is dropped its `try_send(Kill)` can fail if
/// the queue is full; a disconnect without a forwarded `Kill` therefore emits
/// one after the queued commands drain.
fn relay(commands: CbReceiver<Command>, tx: tokio::sync::mpsc::Sender<ProjectionCommand>) {
    let mut killed = false;
    for command in commands.iter() {
        let is_kill = matches!(command, Command::Kill);
        if tx.blocking_send(ProjectionCommand::from(command)).is_err() {
            return;
        }
        if is_kill {
            killed = true;
        }
    }
    if !killed {
        let _ = tx.blocking_send(ProjectionCommand::Kill);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use cob_agent::SessionStatus;
    use cob_term_core::SearchMatch;

    use crate::actor::COMMAND_CAPACITY;
    use crate::{ProcessActivity, SessionKind};

    fn next(peer: &mut ProjectionPeer) -> ProjectionCommand {
        peer.commands
            .blocking_recv()
            .expect("projection command expected")
    }

    #[test]
    fn projection_peer_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ProjectionPeer>();
    }

    #[test]
    fn a_projection_handle_starts_with_stream_identity_and_label_meta() {
        let (handle, peer) = spawn_projection("remote".to_string());
        assert_eq!(handle.label(), "remote");
        assert_eq!(handle.kind(), SessionKind::Ssh);
        assert_eq!(handle.shell_pid(), None);
        assert_eq!(handle.meta().name, "remote");
        assert_eq!(handle.meta().status, SessionStatus::Starting);
        assert!(handle.frames().peek().is_none());
        assert!(handle.current_dir().is_none());
        assert!(handle.shell_name().is_none());
        assert_eq!(handle.search_results(), SearchSnapshot::default());
        assert_eq!(handle.process_activity(), ProcessActivity::default());

        let (second, second_peer) = spawn_projection("second".to_string());
        assert!(
            second.id() > handle.id(),
            "projection ids come from the shared session counter"
        );
        drop(second_peer);
        drop(second);
        drop(peer);
        drop(handle);
    }

    #[test]
    fn publish_frame_is_latest_wins_and_suppresses_unchanged_pictures() {
        let (handle, peer) = spawn_projection("frames".to_string());

        let first = Frame::empty(4, 2);
        assert!(peer.publish_frame(first.clone()));
        handle
            .wake()
            .try_recv()
            .expect("the first frame wakes the UI");
        assert_eq!(handle.frames().take().expect("first frame").cols, 4);
        assert!(handle.frames().take().is_none());

        // Two frames land before the UI takes any: the slot holds the newest.
        assert!(peer.publish_frame(Frame::empty(5, 2)));
        assert!(peer.publish_frame(Frame::empty(6, 2)));
        handle.wake().try_recv().expect("the burst wakes once");
        assert!(
            handle.wake().try_recv().is_err(),
            "coalesced publishes share one wake"
        );
        let latest = handle.frames().take().expect("latest frame");
        assert_eq!((latest.cols, latest.rows), (6, 2));
        assert!(handle.frames().take().is_none());

        // Same picture with only the generation bumped: no publish, no wake.
        let mut same = Frame::clone(&latest);
        same.generation += 1;
        assert!(!peer.publish_frame(same));
        assert!(handle.frames().take().is_none());
        assert!(handle.wake().try_recv().is_err());

        // A real change is still published.
        let mut changed = Frame::clone(&latest);
        changed.cursor.col = 3;
        assert!(peer.publish_frame(changed));
        assert!(handle.wake().try_recv().is_ok());
        assert_eq!(handle.frames().take().expect("changed frame").cursor.col, 3);

        drop(peer);
        drop(handle);
    }

    #[test]
    fn peer_publishes_meta_search_and_events_through_the_handle() {
        let (handle, peer) = spawn_projection("remote".to_string());

        let mut meta = (*handle.meta()).clone();
        meta.title = Some("build".to_string());
        meta.status = SessionStatus::Working;
        peer.publish_meta(meta);
        let seen = handle.meta();
        assert_eq!(seen.title.as_deref(), Some("build"));
        assert_eq!(seen.status, SessionStatus::Working);
        assert!(matches!(handle.events().try_recv(), Ok(SessionEvent::Meta)));

        let snapshot = SearchSnapshot {
            query: "error".to_string(),
            generation: 9,
            matches: vec![SearchMatch {
                line: -2,
                start_col: 1,
                end_line: -2,
                end_col: 5,
            }],
        };
        peer.publish_search(snapshot.clone());
        assert_eq!(handle.search_results(), snapshot);
        assert!(matches!(
            handle.events().try_recv(),
            Ok(SessionEvent::Search)
        ));

        peer.emit_event(SessionEvent::Bell);
        assert!(matches!(handle.events().try_recv(), Ok(SessionEvent::Bell)));
        peer.emit_event(SessionEvent::Clipboard("copy".to_string()));
        match handle.events().try_recv() {
            Ok(SessionEvent::Clipboard(text)) => assert_eq!(text, "copy"),
            other => panic!("unexpected event: {other:?}"),
        }
        peer.exit(Some(4));
        match handle.events().try_recv() {
            Ok(SessionEvent::Exited { code }) => assert_eq!(code, Some(4)),
            other => panic!("unexpected event: {other:?}"),
        }

        drop(peer);
        drop(handle);
    }

    #[test]
    fn handle_commands_are_forwarded_in_order() {
        let (handle, mut peer) = spawn_projection("commands".to_string());
        let agent = AgentRef::new("codex", "Codex", "codex", "#abcdef");
        let palette = Palette::default();

        handle.write(b"a");
        handle.write_pointer(b"p");
        handle.write_text("héllo");
        handle.paste("pasted");
        handle.resize(80, 24);
        handle.resize_initial(100, 30);
        handle.hold_pty(true);
        handle.hold_resize(true);
        handle.set_cell_size(9, 18);
        handle.scroll(-4);
        handle.scroll_to(12);
        handle.scroll_to_bottom();
        handle.search("needle", 5);
        handle.focus(true);
        handle.set_agent(Some(agent.clone()));
        handle.set_agent_from_process(None);
        handle.mark_seen();
        handle.set_palette(palette);
        handle.set_line_timestamps(true);
        handle.set_frame_interval(Duration::from_millis(33));
        handle.set_visible(false);
        handle.kill();

        match next(&mut peer) {
            ProjectionCommand::Write(bytes) => assert_eq!(bytes, b"a"),
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::WritePointer(bytes) => assert_eq!(bytes, b"p"),
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::WriteText(text) => assert_eq!(text, "héllo"),
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::Paste(text) => assert_eq!(text, "pasted"),
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::Resize {
                cols,
                rows,
                immediate,
            } => assert_eq!((cols, rows, immediate), (80, 24, false)),
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::Resize {
                cols,
                rows,
                immediate,
            } => assert_eq!((cols, rows, immediate), (100, 30, true)),
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::HoldPty(held) => assert!(held),
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::HoldResize(held) => assert!(held),
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::SetCellSize { width, height } => {
                assert_eq!((width, height), (9, 18));
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::Scroll(delta) => assert_eq!(delta, -4),
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::ScrollTo(offset) => assert_eq!(offset, 12),
            other => panic!("unexpected command: {other:?}"),
        }
        assert!(matches!(next(&mut peer), ProjectionCommand::ScrollToBottom));
        match next(&mut peer) {
            ProjectionCommand::Search { query, limit } => {
                assert_eq!((query.as_str(), limit), ("needle", 5));
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::Focus(focused) => assert!(focused),
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::SetAgent {
                agent: Some(got),
                source,
            } => {
                assert_eq!(got, agent);
                assert_eq!(source, None);
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::SetAgent {
                agent: None,
                source: Some(AgentSource::Process),
            } => {}
            other => panic!("unexpected command: {other:?}"),
        }
        assert!(matches!(next(&mut peer), ProjectionCommand::MarkSeen));
        match next(&mut peer) {
            ProjectionCommand::SetPalette(got) => assert_eq!(got, palette),
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::SetLineTimestamps(enabled) => assert!(enabled),
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::SetFrameInterval(interval) => {
                assert_eq!(interval, Duration::from_millis(33));
            }
            other => panic!("unexpected command: {other:?}"),
        }
        match next(&mut peer) {
            ProjectionCommand::SetVisible(visible) => assert!(!visible),
            other => panic!("unexpected command: {other:?}"),
        }
        assert!(matches!(next(&mut peer), ProjectionCommand::Kill));
        assert!(
            peer.commands.try_recv().is_err(),
            "no command follows the explicit kill while the handle is alive"
        );

        drop(peer);
        drop(handle);
    }

    #[test]
    fn a_stalled_projection_peer_backpressures_the_handle_without_losing_commands() {
        let (handle, mut peer) = spawn_projection("backpressure".to_string());
        // The peer's bounded queue holds PROJECTION_COMMAND_CAPACITY commands,
        // the relay holds at most one in hand while blocked, and the handle's
        // own bounded queue holds COMMAND_CAPACITY more.
        let capacity = COMMAND_CAPACITY + PROJECTION_COMMAND_CAPACITY + 1;
        let total = capacity * 2;
        let sent = Arc::new(AtomicUsize::new(0));
        let producer_sent = sent.clone();
        let (signal_tx, signal_rx) = crossbeam_channel::unbounded::<usize>();
        let (done_tx, done_rx) = crossbeam_channel::bounded(1);
        let producer = thread::spawn(move || {
            for index in 0..total {
                handle.write(index.to_le_bytes().to_vec());
                producer_sent.fetch_add(1, Ordering::SeqCst);
                let _ = signal_tx.send(index);
            }
            let _ = done_tx.send(());
            handle
        });

        // Exactly the combined capacity is accepted without the peer draining;
        // the next write has to wait.
        for expected in 0..capacity {
            let index = signal_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("command accepted");
            assert_eq!(index, expected);
        }
        assert!(
            done_rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "the handle accepted every command without backpressure"
        );

        // Draining the peer releases the producer; every command arrives once,
        // in order.
        for expected in 0..total {
            match peer.commands.blocking_recv() {
                Some(ProjectionCommand::Write(bytes)) => {
                    assert_eq!(bytes, expected.to_le_bytes().to_vec());
                }
                other => panic!("unexpected projection command: {other:?}"),
            }
        }
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the producer finishes once the peer drains");
        let handle = producer.join().expect("producer thread");
        assert_eq!(sent.load(Ordering::SeqCst), total);

        drop(peer);
        drop(handle);
    }

    #[test]
    fn out_of_band_handle_slots_remain_usable_in_projection_mode() {
        let (handle, peer) = spawn_projection("slots".to_string());

        handle.report_cwd(PathBuf::from("C:\\work"));
        assert_eq!(handle.current_dir(), Some(PathBuf::from("C:\\work")));
        handle.report_shell_name("pwsh".to_string());
        assert_eq!(handle.shell_name().as_deref(), Some("pwsh"));

        let activity = ProcessActivity::observed(2);
        handle.observe_process_activity(activity);
        assert_eq!(handle.process_activity(), activity);
        assert_eq!(
            handle.refresh_process_activity(),
            activity,
            "a projection session has no local process tree to probe"
        );

        drop(peer);
        drop(handle);
    }

    #[test]
    fn dropping_the_handle_sends_kill_to_the_peer() {
        let (handle, mut peer) = spawn_projection("drop".to_string());
        drop(handle);
        match peer.commands.blocking_recv() {
            Some(ProjectionCommand::Kill) => {}
            other => panic!("expected Kill after handle drop, got {other:?}"),
        }
        assert!(
            peer.commands.blocking_recv().is_none(),
            "the relay closes the command queue after the handle is gone"
        );
    }

    #[test]
    fn a_disconnected_peer_never_panics_the_handle() {
        let (handle, peer) = spawn_projection("peer-gone".to_string());
        drop(peer);

        // Writes either queue briefly before the relay exits or fail silently.
        for _ in 0..(COMMAND_CAPACITY * 2) {
            handle.write(b"x");
            handle.write_text("t");
        }
        handle.resize(40, 10);
        handle.scroll(1);
        handle.kill();

        handle.report_cwd(PathBuf::from("/tmp"));
        assert_eq!(handle.current_dir(), Some(PathBuf::from("/tmp")));
        handle.report_shell_name("zsh".to_string());
        assert_eq!(handle.shell_name().as_deref(), Some("zsh"));
        drop(handle);
    }
}
