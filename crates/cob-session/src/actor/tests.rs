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
