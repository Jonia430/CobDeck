use super::super::{Broadcast, WorkspaceState};
use super::{
    MAX_WATCH_PATHS, WATCH_QUIET_DURATION, WatchBatch, WatchMessage, collect_watch_batch,
    prepare_watch_batch, run_watch_loop, watch_batch_wait,
};
use cob_server_protocol::{FilesChangedPayload, TOPIC_FILES_CHANGED, TOPIC_GIT_CHANGED};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn synthetic_batch(events: impl IntoIterator<Item = notify::Result<notify::Event>>) -> WatchBatch {
    let mut events = events.into_iter();
    let now = Instant::now();
    collect_watch_batch(
        Path::new("workspace"),
        events.next().unwrap(),
        |_| {
            events
                .next()
                .map(WatchMessage::Event)
                .ok_or(mpsc::RecvTimeoutError::Timeout)
        },
        || now,
    )
    .unwrap()
}

#[test]
fn watcher_rescan_and_errors_reach_both_subscribers_and_replay() {
    use notify::{Event, EventKind, event::Flag};

    for event in [
        Ok(Event::new(EventKind::Any).set_flag(Flag::Rescan)),
        Ok(Event::new(EventKind::Access(notify::event::AccessKind::Any)).set_flag(Flag::Rescan)),
        Err(notify::Error::generic("lost events")),
    ] {
        let batch = synthetic_batch([event]);
        assert!(batch.overflow && batch.git_changed);
        assert!(batch.paths.is_empty() && batch.tree_paths.is_empty());
        let state = WorkspaceState::new("ws".into());
        let broadcast = Broadcast::new();
        let subscribers = [broadcast.subscribe(None), broadcast.subscribe(None)];
        broadcast.publish(state.publish_batch(&batch));
        for subscriber in subscribers {
            let drain = subscriber.drain();
            assert!(drain.lagged.is_empty());
            let [files, git] = drain.events.as_slice() else {
                panic!("expected one file and one Git event");
            };
            assert_eq!(files.record.topic, TOPIC_FILES_CHANGED);
            assert_eq!(git.record.topic, TOPIC_GIT_CHANGED);
            let payload: FilesChangedPayload =
                serde_json::from_value(files.record.payload.clone()).unwrap();
            assert!(payload.overflow && payload.git_changed);
            assert_eq!(payload.generation, 1);
            assert_eq!(git.record.payload["generation"], payload.generation);
        }
        let replay = state.events_since(0, &[]);
        assert!(!replay.reset);
        assert_eq!(replay.events.len(), 2);
        assert_eq!(replay.events[0].payload["overflow"], true);
    }
}

#[test]
fn watcher_ignores_access_and_only_marks_structural_changes_for_tree_refresh() {
    use notify::event::{AccessKind, CreateKind, DataChange, ModifyKind};
    use notify::{Event, EventKind};

    let access =
        Event::new(EventKind::Access(AccessKind::Read)).add_path("workspace/read.txt".into());
    let write = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
        .add_path("workspace/write.txt".into());
    let create =
        Event::new(EventKind::Create(CreateKind::File)).add_path("workspace/new.txt".into());
    assert_eq!(synthetic_batch([Ok(access.clone())]), WatchBatch::default());
    assert_eq!(
        synthetic_batch([Ok(access), Ok(write), Ok(create)]),
        WatchBatch {
            paths: vec!["new.txt".into(), "write.txt".into()],
            tree_paths: vec!["new.txt".into()],
            overflow: false,
            git_changed: true,
        }
    );
}

#[test]
fn watcher_overflows_only_when_distinct_paths_exceed_the_limit() {
    use notify::{Event, EventKind};

    let events = (0..MAX_WATCH_PATHS)
        .map(|i| Ok(Event::new(EventKind::Any).add_path(format!("workspace/{i}").into())));
    let duplicate = Event::new(EventKind::Any).add_path("workspace/0".into());
    let full = synthetic_batch(events.clone().chain([Ok(duplicate)]));
    assert_eq!(full.paths.len(), MAX_WATCH_PATHS);
    assert!(!full.overflow);
    let extra = Event::new(EventKind::Any).add_path("workspace/extra".into());
    let overflow = synthetic_batch(events.chain([Ok(extra)]));
    assert!(overflow.overflow && overflow.git_changed);
    assert_eq!(overflow.paths.len(), MAX_WATCH_PATHS);
    assert_eq!(overflow.tree_paths.len(), MAX_WATCH_PATHS);
}

#[test]
fn watcher_continuous_input_flushes_before_the_end_and_keeps_the_tail() {
    use std::cell::Cell;

    let start = Instant::now();
    let clock = Cell::new(start);
    let mut events = (0..50)
        .map(|i| {
            let at = start + Duration::from_millis(i * 100);
            let path = format!("workspace/{i:02}");
            (
                at,
                notify::Event::new(notify::EventKind::Any).add_path(path.into()),
            )
        })
        .peekable();
    let mut deliveries = Vec::new();
    let mut paths = Vec::new();
    while let Some((at, first)) = events.next() {
        clock.set(at);
        let batch = collect_watch_batch(
            Path::new("workspace"),
            Ok(first),
            |wait| {
                let deadline = clock.get() + wait;
                if let Some((at, event)) = events.next_if(|(at, _)| *at < deadline) {
                    clock.set(at);
                    Ok(WatchMessage::Event(Ok(event)))
                } else {
                    clock.set(deadline);
                    Err(mpsc::RecvTimeoutError::Timeout)
                }
            },
            || clock.get(),
        )
        .unwrap();
        deliveries.push(clock.get() - start);
        paths.extend(batch.paths);
    }
    assert_eq!(
        deliveries,
        (1..=5).map(Duration::from_secs).collect::<Vec<_>>()
    );
    assert_eq!(
        paths,
        (0..50).map(|i| format!("{i:02}")).collect::<Vec<_>>()
    );
    assert_eq!(watch_batch_wait(start, start, start), WATCH_QUIET_DURATION);
}

#[test]
fn watcher_stops_during_a_burst_without_publishing_stale_paths() {
    for end in [
        Ok(WatchMessage::Stop),
        Err(mpsc::RecvTimeoutError::Disconnected),
    ] {
        let first = notify::Event::new(notify::EventKind::Any).add_path("workspace/file".into());
        let mut end = Some(end);
        let now = Instant::now();
        assert!(
            collect_watch_batch(
                Path::new("workspace"),
                Ok(first),
                |_| end.take().unwrap(),
                || now,
            )
            .is_none()
        );
    }
}

#[test]
fn watcher_batches_do_not_filter_path_names() {
    let root = Path::new("workspace");
    let paths = HashSet::from([
        PathBuf::from(root.join("tmp/a.txt")),
        PathBuf::from(root.join("target/debug/app.exe")),
        PathBuf::from(root.join("node_modules/pkg/a.js")),
        PathBuf::from(root.join(".git/index")),
    ]);
    assert_eq!(
        prepare_watch_batch(root, paths.clone(), paths, false),
        WatchBatch {
            paths: vec![
                ".git/index".to_string(),
                "node_modules/pkg/a.js".to_string(),
                "target/debug/app.exe".to_string(),
                "tmp/a.txt".to_string(),
            ],
            tree_paths: vec![
                ".git/index".to_string(),
                "node_modules/pkg/a.js".to_string(),
                "target/debug/app.exe".to_string(),
                "tmp/a.txt".to_string(),
            ],
            overflow: false,
            git_changed: true,
        }
    );
}

#[test]
fn content_only_events_refresh_git_without_invalidating_the_tree() {
    let root = Path::new("workspace");
    let paths = HashSet::from([PathBuf::from(root.join("src/main.rs"))]);
    assert_eq!(
        prepare_watch_batch(root, paths, HashSet::new(), false),
        WatchBatch {
            paths: vec!["src/main.rs".to_string()],
            tree_paths: Vec::new(),
            overflow: false,
            git_changed: true,
        }
    );
}

#[test]
fn watcher_stop_signal_exits_the_event_thread() {
    let (event_tx, event_rx) = std::sync::mpsc::channel();

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        run_watch_loop(event_rx, PathBuf::from("workspace"), |_| {});
        let _ = done_tx.send(());
    });

    event_tx.send(WatchMessage::Stop).unwrap();
    done_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("the watcher thread must exit when its workspace is left");
    thread.join().unwrap();
}
