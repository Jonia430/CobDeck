use super::*;
use std::time::Instant;

use cob_agent::resolve_registry;
use cob_server_protocol::{
    AgentDiscoveryResult, AgentHealthDto, HostInfoResult, HostListDirsResult,
};

fn synthetic_batch(
    events: impl IntoIterator<Item = notify::Result<notify::Event>>,
) -> WatchBatch {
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
        Ok(
            Event::new(EventKind::Access(notify::event::AccessKind::Any))
                .set_flag(Flag::Rescan),
        ),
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
        let first =
            notify::Event::new(notify::EventKind::Any).add_path("workspace/file".into());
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
fn wait_for_events(stream: &EventStream, timeout: Duration) -> Vec<CoreEvent> {
    let deadline = Instant::now() + timeout;
    loop {
        let collected = stream.drain().events;
        if !collected.is_empty() || Instant::now() >= deadline {
            return collected;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Drain events until one matches `predicate` or `timeout` elapses, and
/// return everything collected so far.
fn wait_for_matching_event(
    stream: &EventStream,
    timeout: Duration,
    mut predicate: impl FnMut(&CoreEvent) -> bool,
) -> Vec<CoreEvent> {
    let deadline = Instant::now() + timeout;
    let mut collected = Vec::new();
    loop {
        let drained = stream.drain().events;
        let matched = drained.iter().any(&mut predicate);
        collected.extend(drained);
        if matched || Instant::now() >= deadline {
            return collected;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn drain_upload_events(stream: &EventStream) -> Vec<UploadProgressEvent> {
    stream
        .drain()
        .events
        .into_iter()
        .filter(|event| event.record.topic == TOPIC_FILES_UPLOAD_PROGRESS)
        .map(|event| {
            serde_json::from_value(event.record.payload).expect("upload event payload")
        })
        .collect()
}

fn drain_download_events(stream: &EventStream) -> Vec<DownloadProgressEvent> {
    stream
        .drain()
        .events
        .into_iter()
        .filter(|event| event.record.topic == TOPIC_FILES_DOWNLOAD_PROGRESS)
        .map(|event| {
            serde_json::from_value(event.record.payload).expect("download event payload")
        })
        .collect()
}

#[test]
fn host_info_reports_configured_home_and_defaults_without_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::new().with_home_dir(dir.path());
    let info: HostInfoResult =
        serde_json::from_value(core.call(METHOD_HOST_INFO, &serde_json::json!({})).unwrap())
            .unwrap();
    assert_eq!(info.home, dir.path().display().to_string());

    let default: HostInfoResult = serde_json::from_value(
        Core::new()
            .call(METHOD_HOST_INFO, &serde_json::json!({}))
            .unwrap(),
    )
    .unwrap();
    assert!(!default.home.is_empty());
}

#[test]
fn host_list_dirs_lists_directories_sorted_and_ignores_files() {
    let dir = tempfile::tempdir().unwrap();
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    for name in ["beta", "Alpha", "gamma"] {
        std::fs::create_dir(canonical.join(name)).unwrap();
    }
    std::fs::create_dir(canonical.join("beta").join("nested")).unwrap();
    std::fs::write(canonical.join("notes.txt"), b"x").unwrap();

    let core = Core::new();
    let listing: HostListDirsResult = serde_json::from_value(
        core.call(
            METHOD_HOST_LIST_DIRS,
            &serde_json::json!({ "path": canonical.display().to_string() }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(listing.path, canonical.display().to_string());
    let names: Vec<&str> = listing
        .dirs
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names, ["Alpha", "beta", "gamma"]);
    for entry in &listing.dirs {
        assert_eq!(
            entry.path,
            canonical.join(&entry.name).display().to_string()
        );
    }
}

#[test]
fn host_list_dirs_caps_at_two_thousand_entries() {
    let dir = tempfile::tempdir().unwrap();
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    for index in 0..2003 {
        std::fs::create_dir(canonical.join(format!("dir-{index:04}"))).unwrap();
    }

    let core = Core::new();
    let listing: HostListDirsResult = serde_json::from_value(
        core.call(
            METHOD_HOST_LIST_DIRS,
            &serde_json::json!({ "path": canonical.display().to_string() }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(listing.dirs.len(), crate::host::MAX_HOST_DIRS);
    let mut sorted = listing.dirs.clone();
    sorted.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.name.cmp(&right.name))
    });
    assert_eq!(listing.dirs, sorted);
}

#[test]
fn host_directory_rpcs_map_invalid_missing_and_not_a_directory_errors() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let child = root.join("child");
    std::fs::create_dir(&child).unwrap();
    let file = root.join("file.txt");
    std::fs::write(&file, b"x").unwrap();
    let core = Core::new();

    let canonical: HostDirResult = serde_json::from_value(
        core.call(
            METHOD_HOST_CANONICAL_DIR,
            &serde_json::json!({ "path": child.display().to_string() }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(canonical.path, child.display().to_string());

    for method in [METHOD_HOST_CANONICAL_DIR, METHOD_HOST_LIST_DIRS] {
        let error = core
            .call(
                method,
                &serde_json::json!({ "path": file.display().to_string() }),
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NotADirectory, "{method}");
        let error = core
            .call(
                method,
                &serde_json::json!({ "path": root.join("missing").display().to_string() }),
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound, "{method}");
        for invalid in [
            serde_json::json!({ "path": "relative/dir" }),
            serde_json::json!({ "path": "" }),
            serde_json::json!({ "path": format!("{}\0x", root.display()) }),
            serde_json::json!({}),
        ] {
            let error = core.call(method, &invalid).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidParams, "{method}: {invalid}");
        }
    }
}

#[test]
fn agent_discover_returns_registry_order_with_consistent_entries() {
    let core = Core::new();
    let result: AgentDiscoveryResult = serde_json::from_value(
        core.call(METHOD_AGENT_DISCOVER, &serde_json::json!({}))
            .unwrap(),
    )
    .unwrap();
    let registry = resolve_registry(&[], &[]);
    let expected: Vec<String> = registry
        .iter()
        .map(|agent| agent.definition.id.clone())
        .collect();
    let actual: Vec<String> = result.agents.iter().map(|entry| entry.id.clone()).collect();
    assert_eq!(actual, expected);
    let chat: AgentDiscoveryResult = serde_json::from_value(
        core.call(
            METHOD_AGENT_DISCOVER,
            &serde_json::json!({"for_chat": true}),
        )
        .unwrap(),
    )
    .unwrap();
    let launchers: Vec<_> = chat.agents.into_iter().map(|entry| entry.id).collect();
    assert_eq!(launchers, expected);
    for entry in &result.agents {
        if entry.installed {
            assert!(
                entry.path.as_deref().is_some_and(|path| !path.is_empty()),
                "installed agent {} must report its executable path",
                entry.id
            );
            assert!(
                matches!(
                    entry.health,
                    AgentHealthDto::Ok | AgentHealthDto::ProbeFailed
                ),
                "unexpected health for installed agent {}: {:?}",
                entry.id,
                entry.health
            );
            if entry.health == AgentHealthDto::ProbeFailed {
                assert_eq!(entry.version, None, "{}", entry.id);
            }
            if entry.version.is_some() {
                assert_eq!(entry.health, AgentHealthDto::Ok, "{}", entry.id);
            }
        } else {
            assert_eq!(entry.path, None, "{}", entry.id);
            assert_eq!(entry.version, None, "{}", entry.id);
            assert_eq!(entry.health, AgentHealthDto::Missing, "{}", entry.id);
        }
    }
}

#[test]
fn tree_delete_forgets_only_the_selected_workspace_after_restart() {
    let state = tempfile::tempdir().unwrap();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let open = || Core::new().with_session_store(state.path().into()).unwrap();
    let core = open();
    let first = core.open_workspace(&a.path().to_string_lossy()).unwrap();
    let second = core.open_workspace(&b.path().to_string_lossy()).unwrap();
    core.call(
        cob_server_protocol::METHOD_TREE_DELETE,
        &serde_json::json!({"workspace_id": first.id}),
    )
    .unwrap();
    drop(core);
    let core = open();
    let manager = core.manager();
    assert_eq!(manager.session.workspaces.len(), 1);
    assert_eq!(manager.session.workspaces[0].id, second.id);
}

#[test]
fn tree_rename_survives_detach_reap_and_daemon_restart() {
    use cob_server_protocol::METHOD_TREE_RENAME;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let open_store = || Core::new().with_session_store(state.path().into()).unwrap();
    let core = open_store();
    core.client_connected();
    let root = dir.path().to_string_lossy();
    let a = core.open_workspace(&root).unwrap();
    let b = core
        .open_workspace(&other.path().to_string_lossy())
        .unwrap();
    core.call(
        METHOD_TREE_RENAME,
        &json!({"workspace_id":a.id,"name":" project "}),
    )
    .unwrap();
    assert_eq!(core.list_workspaces()[0].name, "project");
    assert_eq!(core.open_workspace(&root).unwrap().name, "project");
    core.call(METHOD_TREE_DETACH, &json!({"workspace_id":a.id}))
        .unwrap();
    assert!(!core.reap_sessions(u64::MAX, 1));
    assert_eq!(core.list_workspaces(), vec![b]);
    let reopened = core.open_workspace(&root).unwrap();
    assert_eq!(reopened.id, a.id);
    assert_eq!(reopened.name, "project");
    core.client_disconnected();
    assert!(core.reap_sessions(u64::MAX, 1));
    drop(core);
    let restored = open_store();
    assert_eq!(restored.open_workspace(&root).unwrap().name, "project");
    assert_eq!(restored.list_workspaces().len(), 2);
}

#[test]
fn concurrent_tree_writers_have_one_winner_per_workspace_revision() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let core = Core::new();
    let ws = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let write = |title: &str| {
        let update = json!({"workspace_id":ws.id,"expected_revision":0,
            "layout":{"layout":{"tabs":[{"id":"a","title":title,
            "root":{"type":"leaf","pane_id":"p"}}]},
            "panes":{"p":{"kind":"editor","path":"README.md"}}}});
        barrier.wait();
        core.call(METHOD_TREE_UPDATE, &update)
    };
    let (first, second) = std::thread::scope(|scope| {
        let a = scope.spawn(|| write("A"));
        let b = scope.spawn(|| write("B"));
        (a.join().unwrap(), b.join().unwrap())
    });
    let (winner, loser, title) = if first.is_ok() {
        (first, second, "A")
    } else {
        (second, first, "B")
    };
    assert_eq!(winner.unwrap(), 1);
    assert_eq!(loser.unwrap_err().code, ErrorCode::Conflict);
    let snapshot = core.tree_since(0).unwrap();
    assert_eq!(snapshot.workspaces[0].revision, 1);
    assert_eq!(
        snapshot.workspaces[0].layout.as_ref().unwrap().layout.tabs[0].title,
        title
    );
}

#[test]
fn open_is_idempotent_and_lists_workspaces() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::new();
    let first = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let second = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    assert_eq!(first, second);
    assert_eq!(core.list_workspaces().len(), 1);
    assert!(core.close_workspace(&first.id));
    assert!(!core.close_workspace(&first.id));
    assert!(core.list_workspaces().is_empty());
}

#[test]
fn search_index_follows_workspace_writes_renames_and_external_edits() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("old.txt"), "alpha").unwrap();
    let core = Core::new();
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let workspace = core.workspace(&info.id).unwrap();
    let index = workspace.fs.search_index();
    assert!(Arc::ptr_eq(&index, &workspace.fs.clone().search_index()));
    let hits = |method: &str, query: &str| {
        let result = core
            .call(
                method,
                &json!({
                    "workspace_id": info.id, "query": query,
                    "options": { "fuzzy": true, "limit": 1 }
                }),
            )
            .unwrap();
        assert_eq!(result["truncated"], false);
        result["hits"].as_array().unwrap().clone()
    };
    assert_eq!(hits(METHOD_FILES_SEARCH, "alpha").len(), 1);
    core.call(
        METHOD_FILES_WRITE,
        &json!({
            "workspace_id": info.id, "path": "old.txt", "text": "bravo", "force": true
        }),
    )
    .unwrap();
    assert!(hits(METHOD_FILES_SEARCH, "alpha").is_empty());
    assert_eq!(hits(METHOD_FILES_SEARCH, "bravo").len(), 1);
    core.call(
        METHOD_FILES_RENAME,
        &json!({
            "workspace_id": info.id, "from": "old.txt", "to": "SearchModel.rs"
        }),
    )
    .unwrap();
    assert!(hits(METHOD_FILES_FIND, "old.txt").is_empty());
    assert_eq!(hits(METHOD_FILES_FIND, "smdl")[0]["path"], "SearchModel.rs");
    assert_eq!(
        hits(METHOD_FILES_SEARCH, "bravo")[0]["path"],
        "SearchModel.rs"
    );

    let events = core.event_stream();
    std::fs::write(dir.path().join("SearchModel.rs"), "delta").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while hits(METHOD_FILES_SEARCH, "delta").is_empty() {
        assert!(
            Instant::now() < deadline,
            "watcher did not invalidate cached text"
        );
        let _ = wait_for_events(&events, Duration::from_millis(100));
    }
    assert!(hits(METHOD_FILES_SEARCH, "bravo").is_empty());
}

#[test]
fn watcher_batches_paths_bump_generation_and_log_events() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::new();
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    assert_eq!(info.generation, 0);
    let events_rx = core.event_stream();

    std::fs::write(dir.path().join("hello.txt"), b"hi").unwrap();
    let events = wait_for_events(&events_rx, Duration::from_secs(5));
    assert!(!events.is_empty(), "expected a watcher event");
    let files_event = events
        .iter()
        .find(|event| event.record.topic == TOPIC_FILES_CHANGED)
        .expect("files.changed event");
    let payload: FilesChangedPayload =
        serde_json::from_value(files_event.record.payload.clone()).unwrap();
    assert!(payload.paths.iter().any(|path| path == "hello.txt"));
    assert_eq!(payload.generation, 1);
    assert!(payload.git_changed);

    let (generation, seq) = core.workspace_position(&info.id).unwrap();
    assert_eq!(generation, 1);
    assert!(seq >= 1);

    // Replaying from zero returns the retained events; replaying from the
    // latest position returns none.
    let replay = core.events_since(&info.id, 0, &[]).unwrap();
    assert!(!replay.reset);
    assert!(
        replay
            .events
            .iter()
            .any(|event| event.seq == files_event.record.seq)
    );
    let latest = core.events_since(&info.id, replay.seq, &[]).unwrap();
    assert!(latest.events.is_empty());
    assert!(!latest.reset);
    // A position in the future forces a reset.
    let future = core.events_since(&info.id, replay.seq + 10, &[]).unwrap();
    assert!(future.reset);
}

#[test]
fn event_streams_fan_out_and_invoke_wake() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::new();
    let _info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let first = core.event_stream();
    let wake_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = wake_count.clone();
    let second = core.event_stream_with_wake(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));

    std::fs::write(dir.path().join("fanout.txt"), b"x").unwrap();
    let first_events = wait_for_events(&first, Duration::from_secs(5));
    let second_events = wait_for_events(&second, Duration::from_secs(5));
    assert!(!first_events.is_empty());
    assert!(!second_events.is_empty());
    assert_eq!(
        first_events.first().map(|event| event.record.seq),
        second_events.first().map(|event| event.record.seq)
    );
    assert!(wake_count.load(Ordering::SeqCst) > 0);
}

#[test]
fn live_event_queue_is_bounded_and_reports_lag() {
    let broadcast = Broadcast::new();
    let stream = broadcast.subscribe(None);
    let event = |index: u64| CoreEvent {
        workspace_id: "ws-1".into(),
        record: RecordPayload {
            topic: TOPIC_FILES_CHANGED.into(),
            seq: index,
            payload: Value::Null,
        },
    };
    let total = EVENT_QUEUE_LIMIT as u64 + 10;
    broadcast.publish((1..=total).map(event).collect());
    let drain = stream.drain();
    assert_eq!(drain.events.len(), EVENT_QUEUE_LIMIT);
    assert_eq!(drain.events.first().unwrap().record.seq, 1);
    assert_eq!(
        drain.events.last().unwrap().record.seq,
        EVENT_QUEUE_LIMIT as u64
    );
    assert_eq!(
        drain.lagged,
        vec![LaggedEvents {
            workspace_id: "ws-1".into(),
            dropped: 10,
            seq: total,
        }]
    );
    assert!(stream.drain().events.is_empty());
    assert!(stream.drain().lagged.is_empty());

    drop(stream);
    broadcast.publish(vec![event(total + 1)]);
    assert!(broadcast.subscribers.lock().unwrap().is_empty());
}

#[test]
fn live_queue_coalesces_unread_upload_progress_events() {
    let progress = |workspace: &str, upload: &str, received: u64, seq: u64| CoreEvent {
        workspace_id: workspace.into(),
        record: RecordPayload {
            topic: TOPIC_FILES_UPLOAD_PROGRESS.into(),
            seq,
            payload: serde_json::to_value(UploadProgressEvent {
                workspace_id: workspace.into(),
                upload_id: upload.into(),
                path: "f.bin".into(),
                state: UploadEventState::Progress,
                received,
                size: Some(100),
            })
            .unwrap(),
        },
    };
    let other = |seq: u64| CoreEvent {
        workspace_id: "ws-1".into(),
        record: RecordPayload {
            topic: TOPIC_FILES_CHANGED.into(),
            seq,
            payload: Value::Null,
        },
    };
    let completed = |upload: &str, seq: u64| CoreEvent {
        workspace_id: "ws-1".into(),
        record: RecordPayload {
            topic: TOPIC_FILES_UPLOAD_PROGRESS.into(),
            seq,
            payload: serde_json::to_value(UploadProgressEvent {
                workspace_id: "ws-1".into(),
                upload_id: upload.into(),
                path: "f.bin".into(),
                state: UploadEventState::Completed,
                received: 100,
                size: Some(100),
            })
            .unwrap(),
        },
    };

    let broadcast = Broadcast::new();
    let stream = broadcast.subscribe(None);
    broadcast.publish(vec![
        progress("ws-1", "u-1", 1, 1),
        progress("ws-1", "u-1", 2, 2),
        other(3),
        progress("ws-1", "u-2", 1, 4),
        progress("ws-1", "u-1", 3, 5),
    ]);
    let events = stream.drain().events;
    let seqs: Vec<u64> = events.iter().map(|event| event.record.seq).collect();
    // The latest u-1 snapshot replaces the older queued snapshots and
    // moves to the back, keeping ascending sequence order.
    assert_eq!(seqs, vec![3, 4, 5]);
    let latest: UploadProgressEvent =
        serde_json::from_value(events[2].record.payload.clone()).unwrap();
    assert_eq!(latest.upload_id, "u-1");
    assert_eq!(latest.received, 3);

    // Lifecycle events are not coalesced with progress snapshots.
    broadcast.publish(vec![
        progress("ws-1", "u-1", 4, 6),
        completed("u-1", 7),
        completed("u-1", 8),
    ]);
    let events = stream.drain().events;
    let seqs: Vec<u64> = events.iter().map(|event| event.record.seq).collect();
    assert_eq!(seqs, vec![6, 7, 8]);

    // A burst of progress events for one upload cannot fill the live
    // queue, so it never drops events or reports lag.
    let burst = broadcast.subscribe(None);
    let total = EVENT_QUEUE_LIMIT as u64 + 10;
    broadcast.publish(
        (1..=total)
            .map(|index| progress("ws-1", "u-3", index, index))
            .collect(),
    );
    let drain = burst.drain();
    assert_eq!(drain.events.len(), 1);
    assert_eq!(drain.events[0].record.seq, total);
    assert!(drain.lagged.is_empty());
}

#[test]
fn immediate_git_event_suppresses_metadata_only_watcher_duplicate() {
    let state = WorkspaceState::new("ws-1".into());
    assert_eq!(state.publish_git_change().len(), 1);
    let metadata_batch = WatchBatch {
        paths: vec![".git/index".into()],
        tree_paths: vec![".git/index".into()],
        overflow: false,
        git_changed: true,
    };
    let events = state.publish_batch(&metadata_batch);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].record.topic, TOPIC_FILES_CHANGED);
    let payload: FilesChangedPayload =
        serde_json::from_value(events[0].record.payload.clone()).unwrap();
    assert!(!payload.git_changed);

    // Worktree changes from the same write still raise `git.changed`.
    assert_eq!(state.publish_git_change().len(), 1);
    let worktree_batch = WatchBatch {
        paths: vec!["src/lib.rs".into()],
        tree_paths: vec!["src/lib.rs".into()],
        overflow: false,
        git_changed: true,
    };
    let events = state.publish_batch(&worktree_batch);
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].record.topic, TOPIC_GIT_CHANGED);

    // Without a pending immediate notice, metadata batches keep the event.
    let events = state.publish_batch(&metadata_batch);
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].record.topic, TOPIC_GIT_CHANGED);
}

#[test]
fn events_since_resets_when_log_is_too_old() {
    let state = WorkspaceState::new("ws-1".into());
    for index in 0..4 {
        let batch = WatchBatch {
            paths: vec![format!("f{index}.txt")],
            tree_paths: vec![format!("f{index}.txt")],
            overflow: false,
            git_changed: true,
        };
        state.publish_batch(&batch);
    }
    // Shrink the log to simulate an overflow beyond retention.
    {
        let mut log = state.log.lock().unwrap();
        while log.len() > 2 {
            log.pop_front();
        }
    }
    let result = state.events_since(0, &[]);
    assert!(result.reset);
    assert!(result.events.is_empty());
    let front_seq = {
        let log = state.log.lock().unwrap();
        log.front().unwrap().seq
    };
    let result = state.events_since(front_seq - 1, &[]);
    assert!(!result.reset);
    assert_eq!(result.events.first().unwrap().seq, front_seq);
}

#[test]
fn file_burst_preserves_git_and_signals_interior_replay_gap() {
    let state = WorkspaceState::new("ws-1".into());
    let git = [TOPIC_GIT_CHANGED.to_string()];
    state.append_events(vec![(git[0].clone(), Value::Null)]);
    let live = state.append_events(vec![
        (TOPIC_FILES_CHANGED.into(), Value::Null);
        EVENT_LOG_LIMIT
    ]);
    assert_eq!(live.len(), EVENT_LOG_LIMIT);
    let replay = state.events_since(0, &git);
    assert!(!replay.reset);
    assert_eq!(replay.events.len(), 1);
    assert!(state.events_since(1, &[]).reset);
    assert!(state.events_since(1, &[TOPIC_FILES_CHANGED.into()]).reset);
    let tail = state.events_since(2, &[]);
    assert!(!tail.reset);
    assert_eq!(tail.events.len(), EVENT_LOG_LIMIT - 1);
    assert_eq!(tail.events.last().unwrap().seq, tail.seq);
}

#[test]
fn events_since_filters_topics() {
    let state = WorkspaceState::new("ws-1".into());
    let batch = WatchBatch {
        paths: vec!["a.txt".into()],
        tree_paths: vec!["a.txt".into()],
        overflow: false,
        git_changed: true,
    };
    state.publish_batch(&batch);

    let all = state.events_since(0, &[]);
    assert_eq!(all.events.len(), 2);
    let git = state.events_since(0, &[TOPIC_GIT_CHANGED.to_string()]);
    assert_eq!(git.events.len(), 1);
    assert_eq!(git.events[0].topic, TOPIC_GIT_CHANGED);
    let files = state.events_since(0, &[TOPIC_FILES_CHANGED.to_string()]);
    assert_eq!(files.events.len(), 1);
    assert_eq!(files.events[0].topic, TOPIC_FILES_CHANGED);
    let unknown = state.events_since(0, &["unknown".to_string()]);
    assert!(unknown.events.is_empty());
}

#[test]
fn git_status_cache_reuses_generation_and_invalidates() {
    let state = WorkspaceState::new("ws-1".into());
    let calls = std::cell::Cell::new(0);
    let compute = |generation| {
        calls.set(calls.get() + 1);
        Ok(GitStatusResult {
            workspace_id: "ws-1".into(),
            generation,
            is_repo: true,
            root: "/repo".into(),
            branch: "main".into(),
            upstream: None,
            ahead: 0,
            behind: 0,
            operation: "none".into(),
            files: Vec::new(),
            ignored: Vec::new(),
            error: None,
        })
    };

    let first = state.cached_git_status(3, || compute(3)).unwrap();
    let second = state.cached_git_status(3, || compute(3)).unwrap();
    assert_eq!(first, second);
    assert_eq!(calls.get(), 1, "same generation must reuse the cache");

    let next = state.cached_git_status(4, || compute(4)).unwrap();
    assert_eq!(next.generation, 4);
    assert_eq!(calls.get(), 2, "a new generation must recompute");

    state.invalidate_git_status();
    let _ = state.cached_git_status(4, || compute(4)).unwrap();
    assert_eq!(calls.get(), 3, "a mutation must clear the cache");
}

#[test]
fn claimed_git_write_reports_real_result_after_cancel() {
    let core = Arc::new(Core::new());
    // Pause after the worker has claimed the request but before dispatch.
    let guard = core.keyed_git.lock().unwrap();
    let signal = Arc::new(CancelSignal::default());
    let (send, recv) = std::sync::mpsc::channel();
    core.enqueue_git_write(
        METHOD_GIT_STAGE,
        &serde_json::json!({"idempotency_key": "claimed"}),
        signal.clone(),
        move |result| send.send(result).unwrap(),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut slot = signal.lock().unwrap();
        if slot.1.is_none() {
            slot.0 = true;
            break;
        }
        drop(slot);
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(core.idempotency.try_lock().is_ok());
    drop(guard);
    let error = recv
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidParams);
}

#[test]
fn git_write_publishes_event_immediately_and_refreshes_status() {
    fn run_git(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run_git(root, &["init"]);
    run_git(root, &["config", "user.email", "test@example.com"]);
    run_git(root, &["config", "user.name", "Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
    run_git(root, &["add", "tracked.txt"]);
    run_git(root, &["commit", "-m", "initial"]);

    let core = Core::new();
    let info = core.open_workspace(&root.to_string_lossy()).unwrap();
    let status_params = serde_json::json!({"workspace_id": info.id});
    let initial: GitStatusResult =
        serde_json::from_value(core.call(METHOD_GIT_STATUS, &status_params).unwrap()).unwrap();
    assert!(initial.files.is_empty());

    // A file mutation invalidates the cached status without waiting for
    // the debounced watcher batch. Subscribe before the write so the
    // watcher batch published for that write can be awaited
    // deterministically before staging; otherwise that delayed batch can
    // race with the git write's immediate event and generation.
    let watcher_events = core.event_stream();
    let _: Value = core
        .call(
            METHOD_FILES_WRITE,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "tracked.txt",
                "text": "one\ntwo\n",
                "force": false
            }),
        )
        .unwrap();
    let after_write: GitStatusResult =
        serde_json::from_value(core.call(METHOD_GIT_STATUS, &status_params).unwrap()).unwrap();
    assert!(
        after_write
            .files
            .iter()
            .any(|file| file.path == "tracked.txt" && file.worktree == 'M')
    );
    let is_tracked_batch = |event: &CoreEvent| {
        event.record.topic == TOPIC_FILES_CHANGED
            && serde_json::from_value::<FilesChangedPayload>(event.record.payload.clone())
                .is_ok_and(|payload| payload.paths.iter().any(|path| path == "tracked.txt"))
    };
    let settled =
        wait_for_matching_event(&watcher_events, Duration::from_secs(5), is_tracked_batch);
    assert!(
        settled.iter().any(is_tracked_batch),
        "expected the write's watcher batch before staging"
    );
    drop(watcher_events);
    let (generation_before, _) = core.workspace_position(&info.id).unwrap();

    let events = core.event_stream();
    core.call(
        METHOD_GIT_STAGE,
        &serde_json::json!({
            "workspace_id": info.id,
            "paths": ["tracked.txt"]
        }),
    )
    .unwrap();
    // The event is broadcast synchronously before the RPC response; do not
    // wait for the watcher here.
    let drained = events.drain().events;
    let event = drained
        .iter()
        .find(|event| event.record.topic == TOPIC_GIT_CHANGED)
        .cloned()
        .expect("git write must publish git.changed immediately");
    let payload: GitChangedPayload = serde_json::from_value(event.record.payload).unwrap();
    assert_eq!(payload.workspace_id, info.id);
    assert!(payload.generation > generation_before);

    let staged: GitStatusResult =
        serde_json::from_value(core.call(METHOD_GIT_STATUS, &status_params).unwrap()).unwrap();
    // The watcher may publish its own metadata batch for `.git/index` after
    // the immediate event; the status call must still see at least the
    // immediate generation and reflect the staged state.
    assert!(staged.generation >= payload.generation);
    assert!(
        staged
            .files
            .iter()
            .any(|file| file.path == "tracked.txt" && file.staged && file.index == 'M')
    );
}

#[test]
fn transfers_resume_across_server_restart_and_keep_range_finish() {
    use cob_server_protocol::encode_file_bytes;
    use serde_json::json;
    let state = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    std::fs::write(&source, b"abcdef").unwrap();
    let open = || Core::new().with_session_store(state.path().into()).unwrap();
    let core = open();
    let ws = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let upload = core
        .call(
            METHOD_FILES_UPLOAD_BEGIN,
            &json!({"workspace_id":ws.id,"path":"target","size":4}),
        )
        .unwrap();
    let uid = &upload["upload_id"];
    let chunk = |offset: u64, data: &[u8]| json!({"upload_id":uid,"offset":offset,"data":encode_file_bytes(data)});
    core.call(METHOD_FILES_UPLOAD_CHUNK, &chunk(0, b"ab"))
        .unwrap();
    let begin = json!({"workspace_id":ws.id,"path":"source"});
    let download = core.call(METHOD_FILES_DOWNLOAD_BEGIN, &begin).unwrap();
    let did = &download["download_id"];
    let range = |offset: u64| json!({"download_id":did,"offset":offset,"length":2});
    core.call(METHOD_FILES_DOWNLOAD_CHUNK, &range(0)).unwrap();
    drop(core);

    let store = state.path().join("transfers");
    let part = store.join(format!("{}.part", uid.as_str().unwrap()));
    // Simulate a crash after appending but before committing the new cursor.
    std::fs::write(&part, b"abX").unwrap();
    let core = open();
    assert_eq!(
        core.call(METHOD_FILES_UPLOAD_STATUS, &upload).unwrap()["received"],
        2
    );
    core.call(METHOD_FILES_UPLOAD_CHUNK, &chunk(2, b"cd"))
        .unwrap();
    core.call(METHOD_FILES_UPLOAD_FINISH, &upload).unwrap();
    assert_eq!(std::fs::read(dir.path().join("target")).unwrap(), b"abcd");
    assert!(!part.exists());
    assert_eq!(
        core.call(METHOD_FILES_DOWNLOAD_STATUS, &download).unwrap()["transferred"],
        2
    );
    assert_eq!(
        core.call(METHOD_FILES_DOWNLOAD_CHUNK, &range(4)).unwrap()["data"],
        encode_file_bytes(b"ef")
    );
    core.call(METHOD_FILES_DOWNLOAD_FINISH, &json!({"download_id":did}))
        .unwrap();
    assert_eq!(std::fs::read_dir(&store).unwrap().count(), 0);

    let stale = core.call(METHOD_FILES_DOWNLOAD_BEGIN, &begin).unwrap();
    std::fs::write(&source, b"ABCDEF").unwrap();
    assert_eq!(
        core.call(METHOD_FILES_DOWNLOAD_FINISH, &stale)
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    drop(core);
    let core = open();
    assert_eq!(
        core.call(METHOD_FILES_DOWNLOAD_STATUS, &stale)
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(std::fs::read_dir(store).unwrap().count(), 0);
}

#[test]
fn daemon_idle_exit_keeps_only_attached_workspace_checkpoints() {
    use serde_json::json;
    let state = tempfile::tempdir().unwrap();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let open = || Core::new().with_session_store(state.path().into()).unwrap();
    let core = open();
    let begin = |dir: &std::path::Path| {
        let ws = core.open_workspace(&dir.to_string_lossy()).unwrap();
        let upload = core
            .call(
                METHOD_FILES_UPLOAD_BEGIN,
                &json!({"workspace_id":ws.id,"path":"target","size":4}),
            )
            .unwrap();
        (ws.id, upload)
    };
    let (_, live) = begin(a.path());
    let (id, detached) = begin(b.path());
    core.call(METHOD_TREE_DETACH, &json!({"workspace_id":id}))
        .unwrap();
    assert!(core.reap_sessions(u64::MAX, 1));
    drop(core);
    let restarted = open();
    assert_eq!(
        restarted.call(METHOD_FILES_UPLOAD_STATUS, &live).unwrap()["received"],
        0
    );
    assert_eq!(
        restarted
            .call(METHOD_FILES_UPLOAD_STATUS, &detached)
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}

#[test]
fn expired_and_orphaned_staging_files_are_removed_on_restart() {
    let state = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let core = Core::new().with_session_store(state.path().into()).unwrap();
    let ws = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let upload = core
        .call(
            METHOD_FILES_UPLOAD_BEGIN,
            &serde_json::json!({"workspace_id":ws.id,"path":"target"}),
        )
        .unwrap();
    drop(core);
    let store = state.path().join("transfers");
    std::fs::write(store.join("upload-orphan.part"), b"x").unwrap();
    let core = Core::new()
        .with_transfer_idle_timeout(Duration::ZERO)
        .with_session_store(state.path().into())
        .unwrap();
    assert!(core.call(METHOD_FILES_UPLOAD_STATUS, &upload).is_err());
    assert_eq!(std::fs::read_dir(store).unwrap().count(), 0);
    assert!(!dir.path().join("target").exists());
}

#[test]
fn chunked_upload_and_download_round_trip() {
    use cob_server_protocol::{
        DownloadBeginResult, FileChunk, FileWriteResult, UploadBeginResult, UploadProgress,
        decode_file_bytes, encode_file_bytes,
    };

    let dir = tempfile::tempdir().unwrap();
    let core = Core::new();
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let payload: Vec<u8> = (0..5000u32).map(|value| (value % 251) as u8).collect();

    let begin: UploadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_BEGIN,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "upload.bin",
                "size": payload.len()
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(begin.workspace_id, info.id);
    assert_eq!(begin.path, "upload.bin");
    assert_eq!(
        begin.chunk_size as usize,
        cob_server_protocol::MAX_FILE_CHUNK_BYTES
    );

    let progress: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": begin.upload_id,
                "offset": 0,
                "data": encode_file_bytes(&payload[..3000])
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(progress.received, 3000);

    // A wrong offset is rejected without consuming the session.
    let mismatch = core
        .call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": begin.upload_id,
                "offset": 10,
                "data": encode_file_bytes(&payload[3000..])
            }),
        )
        .unwrap_err();
    assert_eq!(mismatch.code, ErrorCode::InvalidParams);

    let progress: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": begin.upload_id,
                "offset": 3000,
                "data": encode_file_bytes(&payload[3000..])
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(progress.received, payload.len() as u64);

    let written: FileWriteResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_FINISH,
            &serde_json::json!({ "upload_id": begin.upload_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(written.path, "upload.bin");
    assert_eq!(written.size, payload.len() as u64);
    assert_eq!(
        std::fs::read(dir.path().join("upload.bin")).unwrap(),
        payload
    );

    // A conditional upload with a stale etag fails before accepting chunks.
    let conflict = core
        .call(
            METHOD_FILES_UPLOAD_BEGIN,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "upload.bin",
                "expected_etag": "stale"
            }),
        )
        .unwrap_err();
    assert_eq!(conflict.code, ErrorCode::Conflict);

    // Cancelling removes the session.
    let cancelled_begin: UploadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_BEGIN,
            &serde_json::json!({ "workspace_id": info.id, "path": "cancelled.bin" }),
        )
        .unwrap(),
    )
    .unwrap();
    let cancelled: OperationResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CANCEL,
            &serde_json::json!({ "upload_id": cancelled_begin.upload_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(cancelled.ok);
    let gone = core
        .call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": cancelled_begin.upload_id,
                "offset": 0,
                "data": encode_file_bytes(b"x")
            }),
        )
        .unwrap_err();
    assert_eq!(gone.code, ErrorCode::NotFound);

    // Download the uploaded bytes in ranges and verify revision metadata.
    let download: DownloadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_BEGIN,
            &serde_json::json!({ "workspace_id": info.id, "path": "upload.bin" }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(download.etag, written.etag);
    assert_eq!(download.size, payload.len() as u64);

    let first: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": download.download_id,
                "offset": 0,
                "length": 2000
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(first.offset, 0);
    assert!(!first.eof);
    assert_eq!(decode_file_bytes(&first.data).unwrap(), payload[..2000]);

    let rest: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": download.download_id,
                "offset": 4000,
                "length": 2000
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(rest.offset, 4000);
    assert!(rest.eof);
    assert_eq!(decode_file_bytes(&rest.data).unwrap(), payload[4000..]);

    let finished: OperationResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_FINISH,
            &serde_json::json!({ "download_id": download.download_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(finished.ok);
    let after_finish = core
        .call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": download.download_id,
                "offset": 0,
                "length": 10
            }),
        )
        .unwrap_err();
    assert_eq!(after_finish.code, ErrorCode::NotFound);
}

#[test]
fn idempotent_file_mutations_and_upload_finish_replay() {
    use cob_server_protocol::{FileWriteResult, UploadBeginResult, UploadProgress};

    let dir = tempfile::tempdir().unwrap();
    let core = Core::new();
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();

    let write_params = serde_json::json!({
        "workspace_id": info.id,
        "path": "note.txt",
        "text": "one\n",
        "idempotency_key": "write-1"
    });
    let first: FileWriteResult =
        serde_json::from_value(core.call(METHOD_FILES_WRITE, &write_params).unwrap()).unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("note.txt")).unwrap(),
        b"one\n"
    );

    // A retry with the same key and params returns the cached result
    // without overwriting a file another writer changed meanwhile.
    std::fs::write(dir.path().join("note.txt"), b"external\n").unwrap();
    let retry: FileWriteResult =
        serde_json::from_value(core.call(METHOD_FILES_WRITE, &write_params).unwrap()).unwrap();
    assert_eq!(retry, first);
    assert_eq!(
        std::fs::read(dir.path().join("note.txt")).unwrap(),
        b"external\n"
    );

    // Reusing the key for different parameters is rejected.
    let mismatch = core
        .call(
            METHOD_FILES_WRITE,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "note.txt",
                "text": "two\n",
                "idempotency_key": "write-1"
            }),
        )
        .unwrap_err();
    assert_eq!(mismatch.code, ErrorCode::InvalidParams);

    // A failed operation is not cached; retrying the same key after the
    // target exists succeeds.
    let delete_params = serde_json::json!({
        "workspace_id": info.id,
        "path": "later.txt",
        "idempotency_key": "delete-1"
    });
    assert_eq!(
        core.call(METHOD_FILES_DELETE, &delete_params)
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    std::fs::write(dir.path().join("later.txt"), b"x").unwrap();
    let deleted: cob_server_protocol::DeleteFileResult =
        serde_json::from_value(core.call(METHOD_FILES_DELETE, &delete_params).unwrap())
            .unwrap();
    assert!(deleted.ok);
    assert!(!deleted.recycled);

    // `files.upload.finish` replays its FileWriteResult even after the
    // upload session has been consumed.
    let begin: UploadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_BEGIN,
            &serde_json::json!({ "workspace_id": info.id, "path": "uploaded.bin", "size": 3 }),
        )
        .unwrap(),
    )
    .unwrap();
    let progress: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": begin.upload_id,
                "offset": 0,
                "data": cob_server_protocol::encode_file_bytes(b"abc")
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(progress.received, 3);
    let finish_params = serde_json::json!({
        "upload_id": begin.upload_id,
        "idempotency_key": "finish-1"
    });
    let finished: FileWriteResult = serde_json::from_value(
        core.call(METHOD_FILES_UPLOAD_FINISH, &finish_params)
            .unwrap(),
    )
    .unwrap();
    std::fs::write(dir.path().join("uploaded.bin"), b"changed").unwrap();
    let replay: FileWriteResult = serde_json::from_value(
        core.call(METHOD_FILES_UPLOAD_FINISH, &finish_params)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(replay, finished);
    assert_eq!(
        std::fs::read(dir.path().join("uploaded.bin")).unwrap(),
        b"changed"
    );
    let reused = core
        .call(
            METHOD_FILES_UPLOAD_FINISH,
            &serde_json::json!({
                "upload_id": "upload-other",
                "idempotency_key": "finish-1"
            }),
        )
        .unwrap_err();
    assert_eq!(reused.code, ErrorCode::InvalidParams);
}

#[test]
fn idempotent_upload_begin_chunk_and_resume() {
    use cob_server_protocol::{
        FileWriteResult, UploadBeginResult, UploadProgress, UploadStatusResult,
    };

    let dir = tempfile::tempdir().unwrap();
    let core = Core::new();
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let payload = b"0123456789ab";

    let begin_params = serde_json::json!({
        "workspace_id": info.id,
        "path": "resume.txt",
        "size": payload.len() as u64,
        "idempotency_key": "upload-begin-1"
    });
    let begin: UploadBeginResult =
        serde_json::from_value(core.call(METHOD_FILES_UPLOAD_BEGIN, &begin_params).unwrap())
            .unwrap();
    let upload_id = begin.upload_id.clone();
    let replay: UploadBeginResult =
        serde_json::from_value(core.call(METHOD_FILES_UPLOAD_BEGIN, &begin_params).unwrap())
            .unwrap();
    assert_eq!(replay, begin);
    let mismatch = core
        .call(
            METHOD_FILES_UPLOAD_BEGIN,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "other.txt",
                "size": payload.len() as u64,
                "idempotency_key": "upload-begin-1"
            }),
        )
        .unwrap_err();
    assert_eq!(mismatch.code, ErrorCode::InvalidParams);

    let first_chunk = serde_json::json!({
        "upload_id": upload_id,
        "offset": 0,
        "data": cob_server_protocol::encode_file_bytes(&payload[..5]),
        "idempotency_key": "upload-chunk-1"
    });
    let progress: UploadProgress =
        serde_json::from_value(core.call(METHOD_FILES_UPLOAD_CHUNK, &first_chunk).unwrap())
            .unwrap();
    assert_eq!(progress.received, 5);
    let replay_progress: UploadProgress =
        serde_json::from_value(core.call(METHOD_FILES_UPLOAD_CHUNK, &first_chunk).unwrap())
            .unwrap();
    assert_eq!(replay_progress, progress);

    // Re-sending the same bytes with another key is an idempotent no-op.
    let duplicate: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": upload_id,
                "offset": 0,
                "data": cob_server_protocol::encode_file_bytes(&payload[..5]),
                "idempotency_key": "upload-chunk-retry"
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(duplicate.received, 5);

    // Different bytes for an already-received range are rejected.
    let conflict = core
        .call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": upload_id,
                "offset": 0,
                "data": cob_server_protocol::encode_file_bytes(b"XXXXX")
            }),
        )
        .unwrap_err();
    assert_eq!(conflict.code, ErrorCode::InvalidParams);
    // Overlapping past the received end is rejected as well.
    let overlap = core
        .call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": upload_id,
                "offset": 3,
                "data": cob_server_protocol::encode_file_bytes(&payload[3..8])
            }),
        )
        .unwrap_err();
    assert_eq!(overlap.code, ErrorCode::InvalidParams);

    let status: UploadStatusResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_STATUS,
            &serde_json::json!({"upload_id": upload_id}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(status.upload_id, upload_id);
    assert_eq!(status.workspace_id, info.id);
    assert_eq!(status.path, "resume.txt");
    assert_eq!(status.received, 5);
    assert_eq!(status.size, Some(payload.len() as u64));

    // Finishing early fails without discarding the open session, so the
    // same key can succeed once the remaining bytes arrive.
    let finish_params = serde_json::json!({
        "upload_id": upload_id,
        "idempotency_key": "finish-resume-1"
    });
    let incomplete = core
        .call(METHOD_FILES_UPLOAD_FINISH, &finish_params)
        .unwrap_err();
    assert_eq!(incomplete.code, ErrorCode::InvalidParams);
    let still_open: UploadStatusResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_STATUS,
            &serde_json::json!({"upload_id": upload_id}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(still_open.received, 5);

    let rest: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": upload_id,
                "offset": status.received,
                "data": cob_server_protocol::encode_file_bytes(&payload[5..])
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(rest.received, payload.len() as u64);
    let written: FileWriteResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_FINISH,
            &serde_json::json!({
                "upload_id": upload_id,
                "idempotency_key": "finish-resume-1"
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(written.size, payload.len() as u64);
    assert_eq!(
        std::fs::read(dir.path().join("resume.txt")).unwrap(),
        payload
    );
    let gone = core
        .call(
            METHOD_FILES_UPLOAD_STATUS,
            &serde_json::json!({"upload_id": upload_id}),
        )
        .unwrap_err();
    assert_eq!(gone.code, ErrorCode::NotFound);
}

#[test]
fn upload_progress_and_cancel_events() {
    use cob_server_protocol::{
        FileWriteResult, OperationResult, UploadBeginResult, UploadProgress, encode_file_bytes,
    };

    let dir = tempfile::tempdir().unwrap();
    let core = Core::new().with_upload_progress_interval(Duration::ZERO);
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let stream = core.event_stream();

    let begin: UploadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_BEGIN,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "events.bin",
                "size": 5
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        drain_upload_events(&stream),
        vec![UploadProgressEvent {
            workspace_id: info.id.clone(),
            upload_id: begin.upload_id.clone(),
            path: "events.bin".into(),
            state: UploadEventState::Started,
            received: 0,
            size: Some(5),
        }]
    );

    let chunk_params = serde_json::json!({
        "upload_id": begin.upload_id,
        "offset": 0,
        "data": encode_file_bytes(b"he"),
        "idempotency_key": "upload-event-chunk-1"
    });
    let progress: UploadProgress =
        serde_json::from_value(core.call(METHOD_FILES_UPLOAD_CHUNK, &chunk_params).unwrap())
            .unwrap();
    assert_eq!(progress.received, 2);
    let events = drain_upload_events(&stream);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, UploadEventState::Progress);
    assert_eq!(events[0].received, 2);
    assert_eq!(events[0].size, Some(5));

    // Replaying the same idempotency key does not publish a second event.
    let replay: UploadProgress =
        serde_json::from_value(core.call(METHOD_FILES_UPLOAD_CHUNK, &chunk_params).unwrap())
            .unwrap();
    assert_eq!(replay, progress);
    assert!(drain_upload_events(&stream).is_empty());

    // Re-sending already-received bytes without a key is a no-op with no
    // progress event because `received` did not advance.
    let duplicate: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": begin.upload_id,
                "offset": 0,
                "data": encode_file_bytes(b"he")
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(duplicate.received, 2);
    assert!(drain_upload_events(&stream).is_empty());

    let rest: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": begin.upload_id,
                "offset": 2,
                "data": encode_file_bytes(b"llo")
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(rest.received, 5);
    let events = drain_upload_events(&stream);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, UploadEventState::Progress);
    assert_eq!(events[0].received, 5);

    let written: FileWriteResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_FINISH,
            &serde_json::json!({ "upload_id": begin.upload_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(written.size, 5);
    assert_eq!(
        drain_upload_events(&stream),
        vec![UploadProgressEvent {
            workspace_id: info.id.clone(),
            upload_id: begin.upload_id.clone(),
            path: "events.bin".into(),
            state: UploadEventState::Completed,
            received: 5,
            size: Some(5),
        }]
    );

    // Cancel emits a terminal event carrying the current progress; a
    // repeated cancel stays ok and emits nothing.
    let cancel_begin: UploadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_BEGIN,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "cancel.bin"
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let started = drain_upload_events(&stream);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].state, UploadEventState::Started);
    assert_eq!(started[0].size, None);
    let _: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": cancel_begin.upload_id,
                "offset": 0,
                "data": encode_file_bytes(b"ab")
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(drain_upload_events(&stream).len(), 1);

    let cancelled: OperationResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CANCEL,
            &serde_json::json!({ "upload_id": cancel_begin.upload_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(cancelled.ok);
    assert_eq!(
        drain_upload_events(&stream),
        vec![UploadProgressEvent {
            workspace_id: info.id.clone(),
            upload_id: cancel_begin.upload_id.clone(),
            path: "cancel.bin".into(),
            state: UploadEventState::Cancelled,
            received: 2,
            size: None,
        }]
    );
    let repeat: OperationResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CANCEL,
            &serde_json::json!({ "upload_id": cancel_begin.upload_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(repeat.ok);
    assert!(drain_upload_events(&stream).is_empty());
    let gone = core
        .call(
            METHOD_FILES_UPLOAD_STATUS,
            &serde_json::json!({ "upload_id": cancel_begin.upload_id }),
        )
        .unwrap_err();
    assert_eq!(gone.code, ErrorCode::NotFound);

    // Upload events are retained in the workspace log and filterable by
    // topic like filesystem and Git events. Retained progress snapshots
    // are coalesced per upload, and terminal events supersede them.
    let since = core
        .events_since(&info.id, 0, &[TOPIC_FILES_UPLOAD_PROGRESS.to_string()])
        .unwrap();
    assert!(!since.reset);
    assert_eq!(since.events.len(), 4);
    assert!(
        since
            .events
            .iter()
            .all(|event| event.topic == TOPIC_FILES_UPLOAD_PROGRESS)
    );
    let states: Vec<UploadEventState> = since
        .events
        .iter()
        .map(|event| {
            serde_json::from_value::<UploadProgressEvent>(event.payload.clone())
                .unwrap()
                .state
        })
        .collect();
    assert_eq!(
        states,
        vec![
            UploadEventState::Started,
            UploadEventState::Completed,
            UploadEventState::Started,
            UploadEventState::Cancelled,
        ]
    );
}

#[test]
fn upload_progress_events_are_throttled_with_immediate_first_snapshot() {
    use cob_server_protocol::{
        FileWriteResult, UploadBeginResult, UploadProgress, UploadStatusResult,
        encode_file_bytes,
    };

    let dir = tempfile::tempdir().unwrap();
    let core = Core::new().with_upload_progress_interval(Duration::from_secs(60));
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let stream = core.event_stream();

    let begin: UploadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_BEGIN,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "throttle.bin",
                "size": 4
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let started = drain_upload_events(&stream);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].state, UploadEventState::Started);

    // The first advancing chunk emits immediately (leading edge).
    let _: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": begin.upload_id,
                "offset": 0,
                "data": encode_file_bytes(b"ab")
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let first = drain_upload_events(&stream);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].state, UploadEventState::Progress);
    assert_eq!(first[0].received, 2);

    // An immediately following chunk updates the session but is throttled
    // out of the event stream.
    let progress: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": begin.upload_id,
                "offset": 2,
                "data": encode_file_bytes(b"cd")
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(progress.received, 4);
    assert!(drain_upload_events(&stream).is_empty());

    // Status still reports the latest received offset.
    let status: UploadStatusResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_STATUS,
            &serde_json::json!({ "upload_id": begin.upload_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(status.received, 4);

    let written: FileWriteResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_FINISH,
            &serde_json::json!({ "upload_id": begin.upload_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(written.size, 4);
    let terminal = drain_upload_events(&stream);
    assert_eq!(terminal.len(), 1);
    assert_eq!(terminal[0].state, UploadEventState::Completed);
    assert_eq!(terminal[0].received, 4);

    let since = core
        .events_since(&info.id, 0, &[TOPIC_FILES_UPLOAD_PROGRESS.to_string()])
        .unwrap();
    let states: Vec<UploadEventState> = since
        .events
        .iter()
        .map(|event| {
            serde_json::from_value::<UploadProgressEvent>(event.payload.clone())
                .unwrap()
                .state
        })
        .collect();
    assert_eq!(
        states,
        vec![UploadEventState::Started, UploadEventState::Completed,],
        "throttled snapshots and superseded progress must not consume event-log slots"
    );

    // Once the interval elapses, a later advancing chunk emits progress.
    let dir2 = tempfile::tempdir().unwrap();
    let core = Core::new().with_upload_progress_interval(Duration::from_millis(20));
    let info = core.open_workspace(&dir2.path().to_string_lossy()).unwrap();
    let stream = core.event_stream();
    let begin: UploadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_BEGIN,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "later.bin",
                "size": 4
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(drain_upload_events(&stream).len(), 1);
    let _: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": begin.upload_id,
                "offset": 0,
                "data": encode_file_bytes(b"ab")
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(drain_upload_events(&stream).len(), 1);
    std::thread::sleep(Duration::from_millis(40));
    let _: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": begin.upload_id,
                "offset": 2,
                "data": encode_file_bytes(b"cd")
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let events = drain_upload_events(&stream);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, UploadEventState::Progress);
    assert_eq!(events[0].received, 4);
}

#[test]
fn upload_progress_log_coalesces_per_upload_and_respects_quota() {
    let upload_event = |upload_id: &str, state: UploadEventState, received: u64| {
        (
            TOPIC_FILES_UPLOAD_PROGRESS.to_string(),
            serde_json::to_value(UploadProgressEvent {
                workspace_id: "ws-1".into(),
                upload_id: upload_id.into(),
                path: "f.bin".into(),
                state,
                received,
                size: Some(100),
            })
            .unwrap(),
        )
    };
    let progress = |upload_id: &str, received: u64| {
        upload_event(upload_id, UploadEventState::Progress, received)
    };
    let files_event = || (TOPIC_FILES_CHANGED.to_string(), Value::Null);

    // Coalescing replaces the retained progress snapshot for an upload
    // without disturbing interleaved non-upload events.
    let state = WorkspaceState::new("ws-1".into());
    state.append_events(vec![upload_event("u-1", UploadEventState::Started, 0)]);
    state.append_events(vec![progress("u-1", 1)]);
    state.append_events(vec![files_event()]);
    state.append_events(vec![progress("u-1", 2)]);
    state.append_events(vec![progress("u-1", 3)]);
    let since = state.events_since(0, &[]);
    let seqs: Vec<u64> = since.events.iter().map(|event| event.seq).collect();
    assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]));
    let topics: Vec<&str> = since
        .events
        .iter()
        .map(|event| event.topic.as_str())
        .collect();
    assert_eq!(
        topics,
        vec![
            TOPIC_FILES_UPLOAD_PROGRESS,
            TOPIC_FILES_CHANGED,
            TOPIC_FILES_UPLOAD_PROGRESS,
        ]
    );
    let latest: UploadProgressEvent =
        serde_json::from_value(since.events[2].payload.clone()).unwrap();
    assert_eq!(latest.state, UploadEventState::Progress);
    assert_eq!(latest.received, 3);

    // A terminal event supersedes the upload's retained progress snapshot.
    state.append_events(vec![upload_event("u-1", UploadEventState::Completed, 100)]);
    let since = state.events_since(0, &[]);
    let upload_events: Vec<UploadProgressEvent> = since
        .events
        .iter()
        .filter(|event| event.topic == TOPIC_FILES_UPLOAD_PROGRESS)
        .map(|event| serde_json::from_value(event.payload.clone()).unwrap())
        .collect();
    assert_eq!(upload_events.len(), 2);
    assert_eq!(upload_events[0].state, UploadEventState::Started);
    assert_eq!(upload_events[1].state, UploadEventState::Completed);
    assert_eq!(upload_events[1].received, 100);

    // Another upload's progress is tracked independently.
    state.append_events(vec![upload_event("u-2", UploadEventState::Started, 0)]);
    state.append_events(vec![progress("u-2", 10)]);
    state.append_events(vec![progress("u-2", 20)]);
    let since = state.events_since(0, &[]);
    let upload_events: Vec<UploadProgressEvent> = since
        .events
        .iter()
        .filter(|event| event.topic == TOPIC_FILES_UPLOAD_PROGRESS)
        .map(|event| serde_json::from_value(event.payload.clone()).unwrap())
        .collect();
    assert_eq!(upload_events.len(), 4);
    assert_eq!(upload_events[3].upload_id, "u-2");
    assert_eq!(upload_events[3].state, UploadEventState::Progress);
    assert_eq!(upload_events[3].received, 20);

    // The progress quota drops the oldest progress snapshots first.
    let quota_state = WorkspaceState::new("ws-1".into());
    let total = TRANSFER_PROGRESS_LOG_LIMIT + 5;
    for index in 0..total {
        quota_state.append_events(vec![progress(&format!("u-{index}"), index as u64 + 1)]);
    }
    let log = quota_state.log.lock().unwrap();
    let retained: Vec<UploadProgressEvent> = log
        .iter()
        .filter(|record| record.topic == TOPIC_FILES_UPLOAD_PROGRESS)
        .map(|record| serde_json::from_value(record.payload.clone()).unwrap())
        .collect();
    assert_eq!(retained.len(), TRANSFER_PROGRESS_LOG_LIMIT);
    let first = format!("u-{}", total - TRANSFER_PROGRESS_LOG_LIMIT);
    let last = format!("u-{}", total - 1);
    assert_eq!(retained.first().unwrap().upload_id, first);
    assert_eq!(retained.last().unwrap().upload_id, last);
    assert!(!retained.iter().any(|event| event.upload_id == "u-0"));
    drop(log);

    // A log full of non-progress events keeps them and still broadcasts
    // the progress event, but does not retain a progress snapshot.
    let full_state = WorkspaceState::new("ws-1".into());
    full_state.append_events(
        (0..EVENT_LOG_LIMIT)
            .map(|_| files_event())
            .collect::<Vec<_>>(),
    );
    let broadcasted = full_state.append_events(vec![progress("u-1", 1)]);
    assert_eq!(broadcasted.len(), 1);
    assert_eq!(broadcasted[0].record.topic, TOPIC_FILES_UPLOAD_PROGRESS);
    {
        let log = full_state.log.lock().unwrap();
        assert_eq!(log.len(), EVENT_LOG_LIMIT);
        assert!(log.iter().all(|record| record.topic == TOPIC_FILES_CHANGED));
    }
    let since = full_state.events_since(EVENT_LOG_LIMIT as u64, &[]);
    assert!(!since.reset);
    assert!(since.events.is_empty());

    // When a full log mixes non-progress and progress events, a new
    // progress snapshot evicts the oldest progress instead of a
    // non-progress event.
    let mixed = WorkspaceState::new("ws-1".into());
    let mut seed: Vec<_> = (0..EVENT_LOG_LIMIT - 2).map(|_| files_event()).collect();
    seed.push(progress("u-a", 1));
    seed.push(progress("u-b", 1));
    mixed.append_events(seed);
    mixed.append_events(vec![progress("u-c", 1)]);
    let since = mixed.events_since(0, &[]);
    let files_count = since
        .events
        .iter()
        .filter(|event| event.topic == TOPIC_FILES_CHANGED)
        .count();
    assert_eq!(files_count, EVENT_LOG_LIMIT - 2);
    let progress_ids: Vec<String> = since
        .events
        .iter()
        .filter(|event| event.topic == TOPIC_FILES_UPLOAD_PROGRESS)
        .map(|event| {
            serde_json::from_value::<UploadProgressEvent>(event.payload.clone())
                .unwrap()
                .upload_id
        })
        .collect();
    assert_eq!(progress_ids, vec!["u-b".to_string(), "u-c".to_string()]);
    assert_eq!(since.events[0].topic, TOPIC_FILES_CHANGED);
}

#[test]
fn download_progress_and_cancel_events() {
    use cob_server_protocol::{
        DownloadBeginResult, FileChunk, OperationResult, decode_file_bytes,
    };

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("events.bin"), b"hello").unwrap();
    std::fs::write(dir.path().join("cancel.bin"), b"abcdef").unwrap();
    let core = Core::new().with_download_progress_interval(Duration::ZERO);
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let stream = core.event_stream();

    let begin: DownloadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_BEGIN,
            &serde_json::json!({ "workspace_id": info.id, "path": "events.bin" }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        drain_download_events(&stream),
        vec![DownloadProgressEvent {
            workspace_id: info.id.clone(),
            download_id: begin.download_id.clone(),
            path: "events.bin".into(),
            state: DownloadEventState::Started,
            transferred: 0,
            size: 5,
        }]
    );

    let first: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": begin.download_id,
                "offset": 0,
                "length": 2
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(decode_file_bytes(&first.data).unwrap(), b"he");
    let events = drain_download_events(&stream);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, DownloadEventState::Progress);
    assert_eq!(events[0].transferred, 2);
    assert_eq!(events[0].size, 5);

    // A repeated range read counts toward the cumulative bytes served.
    let repeat: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": begin.download_id,
                "offset": 0,
                "length": 2
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(decode_file_bytes(&repeat.data).unwrap(), b"he");
    let events = drain_download_events(&stream);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, DownloadEventState::Progress);
    assert_eq!(events[0].transferred, 4);

    let rest: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": begin.download_id,
                "offset": 2,
                "length": 3
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(rest.eof);
    assert_eq!(decode_file_bytes(&rest.data).unwrap(), b"llo");
    let events = drain_download_events(&stream);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].transferred, 7);

    let finished: OperationResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_FINISH,
            &serde_json::json!({ "download_id": begin.download_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(finished.ok);
    assert_eq!(
        drain_download_events(&stream),
        vec![DownloadProgressEvent {
            workspace_id: info.id.clone(),
            download_id: begin.download_id.clone(),
            path: "events.bin".into(),
            state: DownloadEventState::Completed,
            transferred: 7,
            size: 5,
        }]
    );

    // Cancel emits a terminal event carrying the bytes served so far; a
    // repeated cancel stays ok and emits nothing.
    let cancel_begin: DownloadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_BEGIN,
            &serde_json::json!({ "workspace_id": info.id, "path": "cancel.bin" }),
        )
        .unwrap(),
    )
    .unwrap();
    let started = drain_download_events(&stream);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].state, DownloadEventState::Started);
    assert_eq!(started[0].size, 6);
    let _: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": cancel_begin.download_id,
                "offset": 0,
                "length": 4
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(drain_download_events(&stream).len(), 1);

    let cancelled: OperationResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CANCEL,
            &serde_json::json!({ "download_id": cancel_begin.download_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(cancelled.ok);
    assert_eq!(
        drain_download_events(&stream),
        vec![DownloadProgressEvent {
            workspace_id: info.id.clone(),
            download_id: cancel_begin.download_id.clone(),
            path: "cancel.bin".into(),
            state: DownloadEventState::Cancelled,
            transferred: 4,
            size: 6,
        }]
    );
    let repeat_cancel: OperationResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CANCEL,
            &serde_json::json!({ "download_id": cancel_begin.download_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(repeat_cancel.ok);
    assert!(drain_download_events(&stream).is_empty());
    let gone = core
        .call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": cancel_begin.download_id,
                "offset": 0,
                "length": 1
            }),
        )
        .unwrap_err();
    assert_eq!(gone.code, ErrorCode::NotFound);

    // Download events are retained in the workspace log and filterable by
    // topic; coalescing leaves one started/terminal pair per download.
    let since = core
        .events_since(&info.id, 0, &[TOPIC_FILES_DOWNLOAD_PROGRESS.to_string()])
        .unwrap();
    assert!(!since.reset);
    assert_eq!(since.events.len(), 4);
    assert!(
        since
            .events
            .iter()
            .all(|event| event.topic == TOPIC_FILES_DOWNLOAD_PROGRESS)
    );
    let states: Vec<DownloadEventState> = since
        .events
        .iter()
        .map(|event| {
            serde_json::from_value::<DownloadProgressEvent>(event.payload.clone())
                .unwrap()
                .state
        })
        .collect();
    assert_eq!(
        states,
        vec![
            DownloadEventState::Started,
            DownloadEventState::Completed,
            DownloadEventState::Started,
            DownloadEventState::Cancelled,
        ]
    );
    assert_eq!(
        std::fs::read(dir.path().join("events.bin")).unwrap(),
        b"hello"
    );
}

#[test]
fn download_progress_events_are_throttled_with_immediate_first_snapshot() {
    use cob_server_protocol::{DownloadBeginResult, FileChunk, OperationResult};

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("throttle.bin"), b"abcd").unwrap();
    let core = Core::new().with_download_progress_interval(Duration::from_secs(60));
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let stream = core.event_stream();

    let begin: DownloadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_BEGIN,
            &serde_json::json!({ "workspace_id": info.id, "path": "throttle.bin" }),
        )
        .unwrap(),
    )
    .unwrap();
    let started = drain_download_events(&stream);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].state, DownloadEventState::Started);

    // The first advancing chunk emits immediately (leading edge).
    let _: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": begin.download_id,
                "offset": 0,
                "length": 2
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let first = drain_download_events(&stream);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].state, DownloadEventState::Progress);
    assert_eq!(first[0].transferred, 2);

    // A following chunk inside the interval updates the session but is
    // throttled out of the event stream.
    let _: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": begin.download_id,
                "offset": 2,
                "length": 2
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(drain_download_events(&stream).is_empty());

    let finished: OperationResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_FINISH,
            &serde_json::json!({ "download_id": begin.download_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(finished.ok);
    let terminal = drain_download_events(&stream);
    assert_eq!(terminal.len(), 1);
    assert_eq!(terminal[0].state, DownloadEventState::Completed);
    assert_eq!(terminal[0].transferred, 4);

    let since = core
        .events_since(&info.id, 0, &[TOPIC_FILES_DOWNLOAD_PROGRESS.to_string()])
        .unwrap();
    let states: Vec<DownloadEventState> = since
        .events
        .iter()
        .map(|event| {
            serde_json::from_value::<DownloadProgressEvent>(event.payload.clone())
                .unwrap()
                .state
        })
        .collect();
    assert_eq!(
        states,
        vec![DownloadEventState::Started, DownloadEventState::Completed],
        "throttled snapshots and superseded progress must not consume event-log slots"
    );

    // Once the interval elapses, a later advancing chunk emits progress.
    let dir2 = tempfile::tempdir().unwrap();
    std::fs::write(dir2.path().join("later.bin"), b"abcd").unwrap();
    let core = Core::new().with_download_progress_interval(Duration::from_millis(20));
    let info = core.open_workspace(&dir2.path().to_string_lossy()).unwrap();
    let stream = core.event_stream();
    let begin: DownloadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_BEGIN,
            &serde_json::json!({ "workspace_id": info.id, "path": "later.bin" }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(drain_download_events(&stream).len(), 1);
    let _: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": begin.download_id,
                "offset": 0,
                "length": 2
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(drain_download_events(&stream).len(), 1);
    std::thread::sleep(Duration::from_millis(40));
    let _: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": begin.download_id,
                "offset": 2,
                "length": 2
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let events = drain_download_events(&stream);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].state, DownloadEventState::Progress);
    assert_eq!(events[0].transferred, 4);
}

#[test]
fn live_queue_coalesces_unread_download_progress_events() {
    let download_progress = |download_id: &str, transferred: u64, seq: u64| CoreEvent {
        workspace_id: "ws-1".into(),
        record: RecordPayload {
            topic: TOPIC_FILES_DOWNLOAD_PROGRESS.into(),
            seq,
            payload: serde_json::to_value(DownloadProgressEvent {
                workspace_id: "ws-1".into(),
                download_id: download_id.into(),
                path: "f.bin".into(),
                state: DownloadEventState::Progress,
                transferred,
                size: 100,
            })
            .unwrap(),
        },
    };

    let broadcast = Broadcast::new();
    let stream = broadcast.subscribe(None);
    broadcast.publish(vec![
        download_progress("d-1", 1, 1),
        download_progress("d-2", 1, 2),
        download_progress("d-1", 2, 3),
    ]);
    let events = stream.drain().events;
    let seqs: Vec<u64> = events.iter().map(|event| event.record.seq).collect();
    assert_eq!(seqs, vec![2, 3]);
    let latest: DownloadProgressEvent =
        serde_json::from_value(events[1].record.payload.clone()).unwrap();
    assert_eq!(latest.download_id, "d-1");
    assert_eq!(latest.transferred, 2);

    let burst = broadcast.subscribe(None);
    let total = EVENT_QUEUE_LIMIT as u64 + 10;
    broadcast.publish(
        (1..=total)
            .map(|index| download_progress("d-3", index, index))
            .collect(),
    );
    let drain = burst.drain();
    assert_eq!(drain.events.len(), 1);
    assert_eq!(drain.events[0].record.seq, total);
    assert!(drain.lagged.is_empty());
}

#[test]
fn download_progress_log_coalesces_and_shares_transfer_quota() {
    let download_event = |download_id: &str, state: DownloadEventState, transferred: u64| {
        (
            TOPIC_FILES_DOWNLOAD_PROGRESS.to_string(),
            serde_json::to_value(DownloadProgressEvent {
                workspace_id: "ws-1".into(),
                download_id: download_id.into(),
                path: "f.bin".into(),
                state,
                transferred,
                size: 100,
            })
            .unwrap(),
        )
    };
    let upload_progress = |upload_id: &str, received: u64| {
        (
            TOPIC_FILES_UPLOAD_PROGRESS.to_string(),
            serde_json::to_value(UploadProgressEvent {
                workspace_id: "ws-1".into(),
                upload_id: upload_id.into(),
                path: "f.bin".into(),
                state: UploadEventState::Progress,
                received,
                size: Some(100),
            })
            .unwrap(),
        )
    };
    let files_event = || (TOPIC_FILES_CHANGED.to_string(), Value::Null);

    // Download progress coalesces per download without disturbing
    // interleaved non-download events.
    let state = WorkspaceState::new("ws-1".into());
    state.append_events(vec![download_event("d-1", DownloadEventState::Started, 0)]);
    state.append_events(vec![download_event("d-1", DownloadEventState::Progress, 1)]);
    state.append_events(vec![files_event()]);
    state.append_events(vec![download_event("d-1", DownloadEventState::Progress, 2)]);
    state.append_events(vec![download_event("d-1", DownloadEventState::Progress, 3)]);
    let since = state.events_since(0, &[]);
    let topics: Vec<&str> = since
        .events
        .iter()
        .map(|event| event.topic.as_str())
        .collect();
    assert_eq!(
        topics,
        vec![
            TOPIC_FILES_DOWNLOAD_PROGRESS,
            TOPIC_FILES_CHANGED,
            TOPIC_FILES_DOWNLOAD_PROGRESS,
        ]
    );
    let latest: DownloadProgressEvent =
        serde_json::from_value(since.events[2].payload.clone()).unwrap();
    assert_eq!(latest.state, DownloadEventState::Progress);
    assert_eq!(latest.transferred, 3);

    // A terminal event supersedes the download's retained progress.
    state.append_events(vec![download_event(
        "d-1",
        DownloadEventState::Completed,
        100,
    )]);
    let download_events: Vec<DownloadProgressEvent> = state
        .events_since(0, &[])
        .events
        .iter()
        .filter(|event| event.topic == TOPIC_FILES_DOWNLOAD_PROGRESS)
        .map(|event| serde_json::from_value(event.payload.clone()).unwrap())
        .collect();
    assert_eq!(download_events.len(), 2);
    assert_eq!(download_events[0].state, DownloadEventState::Started);
    assert_eq!(download_events[1].state, DownloadEventState::Completed);

    // Upload and download progress share one quota: after the limit is
    // reached the oldest progress snapshot across both topics is evicted.
    let quota = WorkspaceState::new("ws-1".into());
    let half = TRANSFER_PROGRESS_LOG_LIMIT / 2;
    let mut seed = Vec::new();
    for index in 0..half {
        seed.push(upload_progress(&format!("u-{index}"), index as u64 + 1));
        seed.push(download_event(
            &format!("d-{index}"),
            DownloadEventState::Progress,
            index as u64 + 1,
        ));
    }
    quota.append_events(seed);
    quota.append_events(vec![download_event(
        "d-new",
        DownloadEventState::Progress,
        5,
    )]);
    let log = quota.log.lock().unwrap();
    let retained = log
        .iter()
        .filter(|record| is_retained_progress(record))
        .count();
    assert_eq!(retained, TRANSFER_PROGRESS_LOG_LIMIT);
    assert!(!log.iter().any(|record| {
        transfer_event_identity(&record.topic, &record.payload) == Some(("progress", "u-0"))
    }));
    assert!(log.iter().any(|record| {
        transfer_event_identity(&record.topic, &record.payload) == Some(("progress", "d-new"))
    }));
}

#[test]
fn transfer_progress_log_limit_configures_quota_and_protects_full_log() {
    let upload_progress = |upload_id: &str, received: u64| {
        (
            TOPIC_FILES_UPLOAD_PROGRESS.to_string(),
            serde_json::to_value(UploadProgressEvent {
                workspace_id: "ws-1".into(),
                upload_id: upload_id.into(),
                path: "f.bin".into(),
                state: UploadEventState::Progress,
                received,
                size: Some(100),
            })
            .unwrap(),
        )
    };
    let download_progress = |download_id: &str, transferred: u64| {
        (
            TOPIC_FILES_DOWNLOAD_PROGRESS.to_string(),
            serde_json::to_value(DownloadProgressEvent {
                workspace_id: "ws-1".into(),
                download_id: download_id.into(),
                path: "f.bin".into(),
                state: DownloadEventState::Progress,
                transferred,
                size: 100,
            })
            .unwrap(),
        )
    };
    let files_event = || (TOPIC_FILES_CHANGED.to_string(), Value::Null);
    let retained_progress_ids = |state: &WorkspaceState| -> Vec<String> {
        let log = state.log.lock().unwrap();
        log.iter()
            .filter_map(|record| {
                transfer_event_identity(&record.topic, &record.payload)
                    .map(|(_, id)| id.to_string())
            })
            .collect()
    };

    // Default quota is preserved when no override is configured.
    let default_dir = tempfile::tempdir().unwrap();
    let default_core = Core::new();
    let default_info = default_core
        .open_workspace(&default_dir.path().to_string_lossy())
        .unwrap();
    let default_state = default_core.workspace(&default_info.id).unwrap().state;
    assert_eq!(
        default_state.transfer_progress_log_limit,
        TRANSFER_PROGRESS_LOG_LIMIT
    );

    // Core propagates a custom limit to opened workspaces, and upload and
    // download progress share that quota while non-progress events stay.
    let custom_dir = tempfile::tempdir().unwrap();
    let custom_core = Core::new().with_transfer_progress_log_limit(3);
    let custom_info = custom_core
        .open_workspace(&custom_dir.path().to_string_lossy())
        .unwrap();
    let state = custom_core.workspace(&custom_info.id).unwrap().state;
    assert_eq!(state.transfer_progress_log_limit, 3);
    state.append_events(vec![
        upload_progress("u-0", 1),
        download_progress("d-0", 1),
        files_event(),
        upload_progress("u-1", 2),
        download_progress("d-1", 2),
        upload_progress("u-2", 3),
    ]);
    assert_eq!(retained_progress_ids(&state), vec!["u-1", "d-1", "u-2"]);
    {
        let log = state.log.lock().unwrap();
        assert_eq!(
            log.iter()
                .filter(|record| record.topic == TOPIC_FILES_CHANGED)
                .count(),
            1,
            "non-progress events are never removed by the progress quota"
        );
    }

    // A zero limit falls back to the default quota and is documented on
    // the builder; the workspace state never sees an unbounded quota.
    let zero_dir = tempfile::tempdir().unwrap();
    let zero_core = Core::new().with_transfer_progress_log_limit(0);
    let zero_info = zero_core
        .open_workspace(&zero_dir.path().to_string_lossy())
        .unwrap();
    let zero_state = zero_core.workspace(&zero_info.id).unwrap().state;
    assert_eq!(
        zero_state.transfer_progress_log_limit,
        TRANSFER_PROGRESS_LOG_LIMIT
    );
    let total = TRANSFER_PROGRESS_LOG_LIMIT + 2;
    zero_state.append_events(
        (0..total)
            .map(|index| upload_progress(&format!("z-{index}"), index as u64 + 1))
            .collect(),
    );
    let retained = retained_progress_ids(&zero_state);
    assert_eq!(retained.len(), TRANSFER_PROGRESS_LOG_LIMIT);
    let expected_first = format!("z-{}", total - TRANSFER_PROGRESS_LOG_LIMIT);
    assert_eq!(
        retained.first().map(String::as_str),
        Some(expected_first.as_str())
    );
    assert_eq!(retained.last().map(String::as_str), Some("z-33"));
    assert!(!retained.iter().any(|id| id == "z-0" || id == "z-1"));

    // When the event log is full of non-progress events, a progress event
    // is broadcast but not retained even under a custom quota.
    let full = WorkspaceState::with_transfer_progress_log_limit("ws-full".into(), 1);
    full.append_events(
        (0..EVENT_LOG_LIMIT)
            .map(|_| files_event())
            .collect::<Vec<_>>(),
    );
    let broadcasted = full.append_events(vec![upload_progress("u-1", 1)]);
    assert_eq!(broadcasted.len(), 1);
    assert_eq!(broadcasted[0].record.topic, TOPIC_FILES_UPLOAD_PROGRESS);
    {
        let log = full.log.lock().unwrap();
        assert_eq!(log.len(), EVENT_LOG_LIMIT);
        assert!(log.iter().all(|record| record.topic == TOPIC_FILES_CHANGED));
    }

    // In a mixed full log, evicting an old progress snapshot still
    // protects non-progress events, then the custom quota is enforced.
    let mixed = WorkspaceState::with_transfer_progress_log_limit("ws-mixed".into(), 1);
    let mut seed: Vec<_> = (0..EVENT_LOG_LIMIT - 2).map(|_| files_event()).collect();
    seed.push(upload_progress("u-a", 1));
    seed.push(download_progress("d-b", 1));
    mixed.append_events(seed);
    mixed.append_events(vec![upload_progress("u-c", 1)]);
    assert_eq!(retained_progress_ids(&mixed), vec!["u-c"]);
    let log = mixed.log.lock().unwrap();
    assert_eq!(
        log.iter()
            .filter(|record| record.topic == TOPIC_FILES_CHANGED)
            .count(),
        EVENT_LOG_LIMIT - 2
    );
}

#[test]
fn transfer_lifecycle_log_limit_is_isolated_and_protects_full_log() {
    let upload_event = |upload_id: &str, state: UploadEventState, received: u64| {
        (
            TOPIC_FILES_UPLOAD_PROGRESS.to_string(),
            serde_json::to_value(UploadProgressEvent {
                workspace_id: "ws-1".into(),
                upload_id: upload_id.into(),
                path: "f.bin".into(),
                state,
                received,
                size: Some(100),
            })
            .unwrap(),
        )
    };
    let download_event = |download_id: &str, state: DownloadEventState, transferred: u64| {
        (
            TOPIC_FILES_DOWNLOAD_PROGRESS.to_string(),
            serde_json::to_value(DownloadProgressEvent {
                workspace_id: "ws-1".into(),
                download_id: download_id.into(),
                path: "f.bin".into(),
                state,
                transferred,
                size: 100,
            })
            .unwrap(),
        )
    };
    let upload_progress = |upload_id: &str, received: u64| {
        upload_event(upload_id, UploadEventState::Progress, received)
    };
    let files_event = || (TOPIC_FILES_CHANGED.to_string(), Value::Null);
    let records_of = |state: &WorkspaceState,
                      predicate: fn(&RecordPayload) -> bool|
     -> Vec<(String, String)> {
        let log = state.log.lock().unwrap();
        log.iter()
            .filter(|record| predicate(record))
            .filter_map(|record| {
                let (kind, id) = transfer_event_identity(&record.topic, &record.payload)?;
                Some((id.to_string(), kind.to_string()))
            })
            .collect()
    };
    let lifecycle_records = |state: &WorkspaceState| records_of(state, is_retained_lifecycle);
    let progress_records = |state: &WorkspaceState| records_of(state, is_retained_progress);

    assert_eq!(TRANSFER_LIFECYCLE_LOG_LIMIT, 64);
    let default_dir = tempfile::tempdir().unwrap();
    let default_core = Core::new();
    let default_info = default_core
        .open_workspace(&default_dir.path().to_string_lossy())
        .unwrap();
    let default_state = default_core.workspace(&default_info.id).unwrap().state;
    assert_eq!(
        default_state.transfer_lifecycle_log_limit,
        TRANSFER_LIFECYCLE_LOG_LIMIT
    );

    // Lifecycle and progress quotas are configured independently; upload
    // and download lifecycle events share their quota without evicting
    // progress snapshots or non-transfer events, and vice versa.
    let custom_dir = tempfile::tempdir().unwrap();
    let custom_core = Core::new()
        .with_transfer_progress_log_limit(2)
        .with_transfer_lifecycle_log_limit(2);
    let custom_info = custom_core
        .open_workspace(&custom_dir.path().to_string_lossy())
        .unwrap();
    let state = custom_core.workspace(&custom_info.id).unwrap().state;
    assert_eq!(state.transfer_lifecycle_log_limit, 2);
    state.append_events(vec![
        upload_event("u-0", UploadEventState::Started, 0),
        download_event("d-0", DownloadEventState::Started, 0),
        upload_progress("u-p0", 1),
        upload_event("u-1", UploadEventState::Started, 0),
        download_event("d-1", DownloadEventState::Cancelled, 3),
        files_event(),
        download_event("d-p0", DownloadEventState::Progress, 3),
    ]);
    assert_eq!(
        lifecycle_records(&state),
        vec![
            ("u-1".to_string(), "started".to_string()),
            ("d-1".to_string(), "cancelled".to_string()),
        ]
    );
    assert_eq!(
        progress_records(&state),
        vec![
            ("u-p0".to_string(), "progress".to_string()),
            ("d-p0".to_string(), "progress".to_string()),
        ]
    );
    assert_eq!(
        state
            .log
            .lock()
            .unwrap()
            .iter()
            .filter(|record| record.topic == TOPIC_FILES_CHANGED)
            .count(),
        1,
        "transfer quotas never remove non-transfer events"
    );

    // A terminal lifecycle event still supersedes its own progress
    // snapshot, and the two quotas trim only their own class.
    state.append_events(vec![
        upload_event("u-2", UploadEventState::Started, 0),
        upload_progress("u-2", 2),
        upload_event("u-2", UploadEventState::Completed, 100),
    ]);
    assert_eq!(
        lifecycle_records(&state),
        vec![
            ("u-2".to_string(), "started".to_string()),
            ("u-2".to_string(), "completed".to_string()),
        ]
    );
    assert_eq!(
        progress_records(&state),
        vec![("d-p0".to_string(), "progress".to_string())]
    );

    // A zero lifecycle limit falls back to the default quota.
    let zero_dir = tempfile::tempdir().unwrap();
    let zero_core = Core::new().with_transfer_lifecycle_log_limit(0);
    let zero_info = zero_core
        .open_workspace(&zero_dir.path().to_string_lossy())
        .unwrap();
    let zero_state = zero_core.workspace(&zero_info.id).unwrap().state;
    assert_eq!(
        zero_state.transfer_lifecycle_log_limit,
        TRANSFER_LIFECYCLE_LOG_LIMIT
    );
    let total = TRANSFER_LIFECYCLE_LOG_LIMIT + 2;
    zero_state.append_events(
        (0..total)
            .map(|index| upload_event(&format!("z-{index}"), UploadEventState::Started, 0))
            .collect(),
    );
    let retained = lifecycle_records(&zero_state);
    assert_eq!(retained.len(), TRANSFER_LIFECYCLE_LOG_LIMIT);
    assert_eq!(retained.first().unwrap().0, "z-2");
    assert_eq!(retained.last().unwrap().0, "z-65");

    // A full log of non-transfer events keeps them: a lifecycle event is
    // broadcast but not retained, exactly like a progress snapshot.
    let full = WorkspaceState::with_transfer_lifecycle_log_limit("ws-full".into(), 1);
    full.append_events(
        (0..EVENT_LOG_LIMIT)
            .map(|_| files_event())
            .collect::<Vec<_>>(),
    );
    let broadcasted = full.append_events(vec![
        upload_event("l-1", UploadEventState::Started, 0),
        upload_progress("p-1", 1),
    ]);
    assert_eq!(broadcasted.len(), 2);
    assert_eq!(broadcasted[0].record.topic, TOPIC_FILES_UPLOAD_PROGRESS);
    assert_eq!(broadcasted[1].record.topic, TOPIC_FILES_UPLOAD_PROGRESS);
    {
        let log = full.log.lock().unwrap();
        assert_eq!(log.len(), EVENT_LOG_LIMIT);
        assert!(log.iter().all(|record| record.topic == TOPIC_FILES_CHANGED));
    }

    // In a mixed full log, a lifecycle event evicts the oldest lifecycle
    // event and a progress event evicts the oldest progress snapshot;
    // neither evicts the other class or non-transfer events.
    let mixed = WorkspaceState::with_transfer_lifecycle_log_limit("ws-mixed".into(), 1);
    let mut seed: Vec<_> = (0..EVENT_LOG_LIMIT - 2).map(|_| files_event()).collect();
    seed.push(upload_progress("u-a", 1));
    seed.push(upload_event("l-a", UploadEventState::Started, 0));
    mixed.append_events(seed);
    mixed.append_events(vec![upload_event("l-b", UploadEventState::Completed, 100)]);
    assert_eq!(
        lifecycle_records(&mixed),
        vec![("l-b".to_string(), "completed".to_string())]
    );
    assert_eq!(
        progress_records(&mixed),
        vec![("u-a".to_string(), "progress".to_string())]
    );
    mixed.append_events(vec![upload_progress("u-c", 1)]);
    assert_eq!(
        lifecycle_records(&mixed),
        vec![("l-b".to_string(), "completed".to_string())]
    );
    assert_eq!(
        progress_records(&mixed),
        vec![("u-c".to_string(), "progress".to_string())]
    );
    {
        let log = mixed.log.lock().unwrap();
        assert_eq!(log.len(), EVENT_LOG_LIMIT);
        assert_eq!(
            log.iter()
                .filter(|record| record.topic == TOPIC_FILES_CHANGED)
                .count(),
            EVENT_LOG_LIMIT - 2
        );
    }

    // A full log with progress but no lifecycle events keeps the progress
    // snapshot and drops the new lifecycle event from the retained log.
    let progress_only =
        WorkspaceState::with_transfer_lifecycle_log_limit("ws-progress".into(), 1);
    let mut seed: Vec<_> = (0..EVENT_LOG_LIMIT - 1).map(|_| files_event()).collect();
    seed.push(upload_progress("u-a", 1));
    progress_only.append_events(seed);
    let broadcasted =
        progress_only.append_events(vec![upload_event("l-x", UploadEventState::Started, 0)]);
    assert_eq!(broadcasted.len(), 1);
    assert_eq!(
        lifecycle_records(&progress_only),
        Vec::<(String, String)>::new()
    );
    assert_eq!(
        progress_records(&progress_only),
        vec![("u-a".to_string(), "progress".to_string())]
    );
    {
        let log = progress_only.log.lock().unwrap();
        assert_eq!(log.len(), EVENT_LOG_LIMIT);
        assert_eq!(
            log.iter()
                .filter(|record| record.topic == TOPIC_FILES_CHANGED)
                .count(),
            EVENT_LOG_LIMIT - 1
        );
    }
}

#[test]
fn download_status_reports_progress_and_refreshes_idle_timer() {
    use cob_server_protocol::{
        DownloadBeginResult, DownloadStatusResult, FileChunk, MAX_FILE_CHUNK_BYTES,
        OperationResult, decode_file_bytes,
    };

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("status.bin"), b"0123456789").unwrap();
    let core = Core::new()
        .with_download_progress_interval(Duration::ZERO)
        .with_transfer_idle_timeout(Duration::from_secs(30));
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let stream = core.event_stream();

    let begin: DownloadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_BEGIN,
            &serde_json::json!({ "workspace_id": info.id, "path": "status.bin" }),
        )
        .unwrap(),
    )
    .unwrap();
    drain_download_events(&stream);

    let chunk: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": begin.download_id,
                "offset": 0,
                "length": 4
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(decode_file_bytes(&chunk.data).unwrap(), b"0123");
    drain_download_events(&stream);

    // Make the session look 20s idle (still inside the 30s timeout): the
    // status call must succeed and refresh `last_used` instead of expiring.
    let stale = Instant::now()
        .checked_sub(Duration::from_secs(20))
        .expect("system uptime covers the test idle offset");
    {
        let mut transfers = core.lock_transfers();
        transfers
            .download_mut(&begin.download_id)
            .unwrap()
            .last_used = stale;
    }
    std::thread::sleep(Duration::from_millis(5));

    let status: DownloadStatusResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_STATUS,
            &serde_json::json!({ "download_id": begin.download_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(status.download_id, begin.download_id);
    assert_eq!(status.workspace_id, info.id);
    assert_eq!(status.path, "status.bin");
    assert_eq!(status.transferred, 4);
    assert_eq!(status.size, 10);
    assert_eq!(status.chunk_size, MAX_FILE_CHUNK_BYTES as u32);

    let refreshed = {
        let mut transfers = core.lock_transfers();
        transfers
            .download_mut(&begin.download_id)
            .unwrap()
            .last_used
    };
    assert!(refreshed > stale);
    assert!(drain_download_events(&stream).is_empty());

    let unknown = core
        .call(
            METHOD_FILES_DOWNLOAD_STATUS,
            &serde_json::json!({ "download_id": "download-missing" }),
        )
        .unwrap_err();
    assert_eq!(unknown.code, ErrorCode::NotFound);

    let _: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": begin.download_id,
                "offset": 4,
                "length": 6
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let status: DownloadStatusResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_STATUS,
            &serde_json::json!({ "download_id": begin.download_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(status.transferred, 10);

    let finished: OperationResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_FINISH,
            &serde_json::json!({ "download_id": begin.download_id }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(finished.ok);
    drain_download_events(&stream);
    let gone = core
        .call(
            METHOD_FILES_DOWNLOAD_STATUS,
            &serde_json::json!({ "download_id": begin.download_id }),
        )
        .unwrap_err();
    assert_eq!(gone.code, ErrorCode::NotFound);
}

#[test]
fn idle_transfer_cleanup_publishes_cancel_events_once() {
    use cob_server_protocol::{
        DownloadBeginResult, FileChunk, UploadBeginResult, UploadProgress, decode_file_bytes,
        encode_file_bytes,
    };

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("idle-down.bin"), b"0123456789").unwrap();
    let core = Core::new()
        .with_upload_progress_interval(Duration::ZERO)
        .with_download_progress_interval(Duration::ZERO)
        .with_transfer_idle_timeout(Duration::from_secs(30));
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let upload_stream = core.event_stream();
    let download_stream = core.event_stream();

    let upload_begin: UploadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_BEGIN,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "idle-up.bin",
                "size": 9
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let upload_chunk: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": upload_begin.upload_id,
                "offset": 0,
                "data": encode_file_bytes(b"abcd")
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(upload_chunk.received, 4);

    let download_begin: DownloadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_BEGIN,
            &serde_json::json!({ "workspace_id": info.id, "path": "idle-down.bin" }),
        )
        .unwrap(),
    )
    .unwrap();
    let download_chunk: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": download_begin.download_id,
                "offset": 0,
                "length": 4
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(decode_file_bytes(&download_chunk.data).unwrap(), b"0123");
    assert_eq!(drain_upload_events(&upload_stream).len(), 2);
    assert_eq!(drain_download_events(&download_stream).len(), 2);

    // Backdate both sessions past the idle timeout; the next transfer call
    // expires them and publishes one cancelled event per session.
    let stale = Instant::now()
        .checked_sub(Duration::from_secs(60))
        .expect("system uptime covers the test idle offset");
    {
        let mut transfers = core.lock_transfers();
        transfers
            .upload_mut(&upload_begin.upload_id)
            .unwrap()
            .last_used = stale;
        transfers
            .download_mut(&download_begin.download_id)
            .unwrap()
            .last_used = stale;
    }
    let expired = core
        .call(
            METHOD_FILES_UPLOAD_STATUS,
            &serde_json::json!({ "upload_id": upload_begin.upload_id }),
        )
        .unwrap_err();
    assert_eq!(expired.code, ErrorCode::NotFound);
    assert_eq!(
        drain_upload_events(&upload_stream),
        vec![UploadProgressEvent {
            workspace_id: info.id.clone(),
            upload_id: upload_begin.upload_id.clone(),
            path: "idle-up.bin".into(),
            state: UploadEventState::Cancelled,
            received: 4,
            size: Some(9),
        }]
    );
    assert_eq!(
        drain_download_events(&download_stream),
        vec![DownloadProgressEvent {
            workspace_id: info.id.clone(),
            download_id: download_begin.download_id.clone(),
            path: "idle-down.bin".into(),
            state: DownloadEventState::Cancelled,
            transferred: 4,
            size: 10,
        }]
    );

    // Later cleanup passes see no session left and emit nothing.
    let missing = core
        .call(
            METHOD_FILES_DOWNLOAD_STATUS,
            &serde_json::json!({ "download_id": download_begin.download_id }),
        )
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
    assert!(drain_upload_events(&upload_stream).is_empty());
    assert!(drain_download_events(&download_stream).is_empty());

    // Closing a workspace drops its open transfer sessions without events.
    let upload_begin: UploadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_BEGIN,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "closing-up.bin",
                "size": 4
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let _: UploadProgress = serde_json::from_value(
        core.call(
            METHOD_FILES_UPLOAD_CHUNK,
            &serde_json::json!({
                "upload_id": upload_begin.upload_id,
                "offset": 0,
                "data": encode_file_bytes(b"abcd")
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let download_begin: DownloadBeginResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_BEGIN,
            &serde_json::json!({ "workspace_id": info.id, "path": "idle-down.bin" }),
        )
        .unwrap(),
    )
    .unwrap();
    let _: FileChunk = serde_json::from_value(
        core.call(
            METHOD_FILES_DOWNLOAD_CHUNK,
            &serde_json::json!({
                "download_id": download_begin.download_id,
                "offset": 0,
                "length": 4
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(drain_upload_events(&upload_stream).len(), 2);
    assert_eq!(drain_download_events(&download_stream).len(), 2);

    assert!(core.close_workspace(&info.id));
    let missing = core
        .call(
            METHOD_FILES_UPLOAD_STATUS,
            &serde_json::json!({ "upload_id": upload_begin.upload_id }),
        )
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
    assert!(drain_upload_events(&upload_stream).is_empty());
    assert!(drain_download_events(&download_stream).is_empty());
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn integration_fixture(root: &Path) {
    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.email", "test@example.com"]);
    run_git(root, &["config", "user.name", "Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("file"), "base\n").unwrap();
    run_git(root, &["add", "file"]);
    run_git(root, &["commit", "-m", "base"]);
    run_git(root, &["switch", "-c", "topic"]);
    std::fs::write(root.join("file"), "topic\n").unwrap();
    run_git(root, &["commit", "-am", "topic"]);
    run_git(root, &["switch", "main"]);
}

#[test]
fn integration_operations_recover_and_replay() {
    for (method, label) in [
        (METHOD_GIT_MERGE, "merge"),
        (METHOD_GIT_REBASE, "rebase"),
        (METHOD_GIT_CHERRY_PICK, "cherry-pick"),
    ] {
        assert!(Core::is_git_write(method));
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        integration_fixture(root);
        let core = Core::new();
        let id = core.open_workspace(&root.to_string_lossy()).unwrap().id;
        let call = |action: &str, target: Option<&str>, key: &str| {
            core.call(method, &serde_json::json!({
                "workspace_id": id, "action": action, "target": target, "idempotency_key": key
            }))
        };
        let status = || {
            core.call(METHOD_GIT_STATUS, &serde_json::json!({"workspace_id":id}))
                .unwrap()
        };
        assert_eq!(
            call("start", Some("--abort"), "invalid").unwrap_err().code,
            ErrorCode::InvalidParams
        );
        assert!(call("continue", None, "wrong").is_err());
        let base = run_git(root, &["rev-parse", "HEAD"]);
        let start = || call("start", Some("topic"), "clean").unwrap();
        assert_eq!(start(), start());
        assert_eq!(run_git(root, &["show", "HEAD:file"]), "topic");
        run_git(root, &["reset", "--hard", &base]);
        std::fs::write(root.join("file"), "main\n").unwrap();
        run_git(root, &["commit", "-am", "main"]);
        let before = run_git(root, &["rev-parse", "HEAD"]);
        for action in ["abort", "continue"] {
            assert_eq!(
                call("start", Some("topic"), "conflict").unwrap_err().code,
                ErrorCode::Conflict
            );
            assert_eq!(status()["operation"], label);
            assert!(!run_git(root, &["ls-files", "-u"]).is_empty());
            if action == "continue" {
                std::fs::write(root.join("file"), "resolved\n").unwrap();
                core.call(
                    METHOD_GIT_STAGE,
                    &serde_json::json!({"workspace_id":id,"paths":["file"]}),
                )
                .unwrap();
            }
            call(action, None, action).unwrap_or_else(|e| panic!("{method} {action}: {e:?}"));
            assert_eq!(status()["operation"], "");
            if action == "abort" {
                assert_eq!(run_git(root, &["rev-parse", "HEAD"]), before);
            } else {
                assert_eq!(run_git(root, &["show", "HEAD:file"]), "resolved");
            }
            assert!(run_git(root, &["status", "--porcelain"]).is_empty());
        }
    }
}

#[test]
fn integration_merge_runs_hooks_in_linked_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    integration_fixture(&root);
    run_git(&root, &["worktree", "add", "-b", "linked", "../linked"]);
    let linked = dir.path().join("linked");
    run_git(&linked, &["commit", "--allow-empty", "-m", "diverge"]);
    let hook = root.join(".git/hooks/pre-merge-commit");
    std::fs::write(&hook, "#!/bin/sh\necho blocked > hook-marker\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let core = Core::new();
    let id = core.open_workspace(&linked.to_string_lossy()).unwrap().id;
    let err = core
        .call(
            METHOD_GIT_MERGE,
            &serde_json::json!({"workspace_id":id,"action":"start","target":"topic"}),
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(linked.join("hook-marker").exists());
    core.call(
        METHOD_GIT_MERGE,
        &serde_json::json!({"workspace_id":id,"action":"abort"}),
    )
    .unwrap();
    assert_eq!(run_git(&linked, &["show", "HEAD:file"]), "base");
}

#[test]
fn integration_cherry_pick_smudges_local_lfs() {
    if !std::process::Command::new("git")
        .args(["lfs", "version"])
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    integration_fixture(root);
    run_git(root, &["lfs", "install", "--local", "--skip-repo"]);
    run_git(root, &["switch", "topic"]);
    run_git(root, &["lfs", "track", "*.bin"]);
    std::fs::write(root.join("asset.bin"), b"local content").unwrap();
    run_git(root, &["add", ".gitattributes", "asset.bin"]);
    run_git(root, &["commit", "-m", "asset"]);
    run_git(root, &["switch", "main"]);
    let core = Core::new();
    let id = core.open_workspace(&root.to_string_lossy()).unwrap().id;
    core.call(
        METHOD_GIT_CHERRY_PICK,
        &serde_json::json!({"workspace_id":id,"action":"start","target":"topic"}),
    )
    .unwrap();
    assert!(run_git(root, &["show", "HEAD:asset.bin"]).contains("oid sha256:"));
    assert_eq!(
        std::fs::read(root.join("asset.bin")).unwrap(),
        b"local content"
    );
}

#[test]
fn idempotent_git_mutations_replay() {
    use cob_server_protocol::GitCommitResult;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run_git(root, &["init"]);
    run_git(root, &["config", "user.email", "test@example.com"]);
    run_git(root, &["config", "user.name", "Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
    run_git(root, &["add", "tracked.txt"]);
    run_git(root, &["commit", "-m", "initial"]);

    let core = Core::new();
    let info = core.open_workspace(&root.to_string_lossy()).unwrap();

    std::fs::write(root.join("tracked.txt"), "one\ntwo\n").unwrap();
    let stage_params = serde_json::json!({
        "workspace_id": info.id,
        "paths": ["tracked.txt"],
        "idempotency_key": "stage-1"
    });
    let staged: OperationResult =
        serde_json::from_value(core.call(METHOD_GIT_STAGE, &stage_params).unwrap()).unwrap();
    assert!(staged.ok);
    assert_eq!(run_git(root, &["show", ":tracked.txt"]), "one\ntwo");

    // Replaying the stage call does not stage a later worktree edit.
    std::fs::write(root.join("tracked.txt"), "one\nthree\n").unwrap();
    let replay: OperationResult =
        serde_json::from_value(core.call(METHOD_GIT_STAGE, &stage_params).unwrap()).unwrap();
    assert_eq!(replay, staged);
    assert_eq!(run_git(root, &["show", ":tracked.txt"]), "one\ntwo");

    // The same key with different parameters is rejected.
    let mismatch = core
        .call(
            METHOD_GIT_STAGE,
            &serde_json::json!({
                "workspace_id": info.id,
                "all": true,
                "idempotency_key": "stage-1"
            }),
        )
        .unwrap_err();
    assert_eq!(mismatch.code, ErrorCode::InvalidParams);

    // Replaying a commit returns the cached hash and creates no new commit.
    let commit_params = serde_json::json!({
        "workspace_id": info.id,
        "message": "second",
        "idempotency_key": "commit-1"
    });
    let commit: GitCommitResult =
        serde_json::from_value(core.call(METHOD_GIT_COMMIT, &commit_params).unwrap()).unwrap();
    let replay_commit: GitCommitResult =
        serde_json::from_value(core.call(METHOD_GIT_COMMIT, &commit_params).unwrap()).unwrap();
    assert_eq!(replay_commit, commit);
    assert_eq!(run_git(root, &["rev-list", "--count", "HEAD"]), "2");

    // Branch creation replays its cached success for the same key.
    let initial_branch = run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let branch_params = serde_json::json!({
        "workspace_id": info.id,
        "name": "feature",
        "idempotency_key": "branch-1"
    });
    let created: OperationResult =
        serde_json::from_value(core.call(METHOD_GIT_BRANCH_CREATE, &branch_params).unwrap())
            .unwrap();
    assert!(created.ok);
    let replay_branch: OperationResult =
        serde_json::from_value(core.call(METHOD_GIT_BRANCH_CREATE, &branch_params).unwrap())
            .unwrap();
    assert_eq!(replay_branch, created);
    let switched: OperationResult = serde_json::from_value(
        core.call(
            METHOD_GIT_BRANCH_SWITCH,
            &serde_json::json!({
                "workspace_id": info.id,
                "name": initial_branch
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(switched.ok);

    // A failed branch creation is not cached: retrying the same key after
    // the branch is deleted succeeds.
    let retry_params = serde_json::json!({
        "workspace_id": info.id,
        "name": "feature",
        "idempotency_key": "branch-2"
    });
    assert_eq!(
        core.call(METHOD_GIT_BRANCH_CREATE, &retry_params)
            .unwrap_err()
            .code,
        ErrorCode::AlreadyExists
    );
    let deleted: OperationResult = serde_json::from_value(
        core.call(
            METHOD_GIT_BRANCH_DELETE,
            &serde_json::json!({ "workspace_id": info.id, "name": "feature" }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(deleted.ok);
    let recreated: OperationResult =
        serde_json::from_value(core.call(METHOD_GIT_BRANCH_CREATE, &retry_params).unwrap())
            .unwrap();
    assert!(recreated.ok);

    // Invalid keys are rejected for Git writes before dispatch.
    let bad_key = core
        .call(
            METHOD_GIT_PUSH,
            &serde_json::json!({
                "workspace_id": info.id,
                "idempotency_key": ""
            }),
        )
        .unwrap_err();
    assert_eq!(bad_key.code, ErrorCode::InvalidParams);
}

#[test]
fn call_cancellable_cancels_walkers_and_git_queries() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hit.txt"), "needle\n").unwrap();
    let core = Core::new();
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();

    let search_params = serde_json::json!({"workspace_id": info.id, "query": "needle"});
    let find_params = serde_json::json!({"workspace_id": info.id, "query": "hit"});
    let cancelled = CancelSignal::new((true, None));
    assert_eq!(
        core.call_cancellable(METHOD_FILES_SEARCH, &search_params, Some(&cancelled))
            .unwrap_err()
            .code,
        ErrorCode::Cancelled
    );
    assert_eq!(
        core.call_cancellable(METHOD_FILES_FIND, &find_params, Some(&cancelled))
            .unwrap_err()
            .code,
        ErrorCode::Cancelled
    );

    // An uncancelled call returns the same result as Core::call.
    let live = CancelSignal::new((false, None));
    let via_call = core.call(METHOD_FILES_SEARCH, &search_params).unwrap();
    let via_cancellable = core
        .call_cancellable(METHOD_FILES_SEARCH, &search_params, Some(&live))
        .unwrap();
    let expected: cob_server_protocol::FilesSearchResult =
        serde_json::from_value(via_call).unwrap();
    let result: cob_server_protocol::FilesSearchResult =
        serde_json::from_value(via_cancellable).unwrap();
    assert_eq!(result.hits, expected.hits);
    assert_eq!(result.truncated, expected.truncated);
    assert_eq!(result.timed_out, expected.timed_out);
    assert_eq!(result.files_scanned, expected.files_scanned);
    assert_eq!(result.files_skipped, expected.files_skipped);
    assert!(result.hits.iter().any(|hit| hit.path == "hit.txt"));
    let found: cob_server_protocol::FilesFindResult = serde_json::from_value(
        core.call_cancellable(METHOD_FILES_FIND, &find_params, Some(&live))
            .unwrap(),
    )
    .unwrap();
    assert!(found.hits.iter().any(|hit| hit.path == "hit.txt"));

    for method in [
        METHOD_GIT_STATUS,
        METHOD_GIT_DIFF,
        METHOD_GIT_LOG,
        METHOD_GIT_SHOW,
        METHOD_GIT_BRANCHES,
    ] {
        assert_eq!(core.call_cancellable(method, &serde_json::json!({"workspace_id":info.id,"path":"hit.txt","revision":"HEAD","limit":10}), Some(&cancelled)).unwrap_err().code, ErrorCode::Cancelled);
    }
    // Other methods ignore a cancelled signal.
    let listed = core
        .call_cancellable(
            METHOD_WORKSPACE_LIST,
            &serde_json::json!({}),
            Some(&cancelled),
        )
        .unwrap();
    assert_eq!(
        listed,
        core.call(METHOD_WORKSPACE_LIST, &serde_json::json!({}))
            .unwrap()
    );
}

#[test]
fn dispatch_rejects_unknown_methods_and_bad_params() {
    let core = Core::new();
    let error = core.call("nope", &serde_json::json!({})).unwrap_err();
    assert_eq!(error.code, ErrorCode::UnknownMethod);
    let error = core
        .call(METHOD_FILES_LIST, &serde_json::json!({"workspace_id": 3}))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidParams);
    let error = core
        .call(
            METHOD_FILES_LIST,
            &serde_json::json!({"workspace_id": "ws-404"}),
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);

    let error = core
        .call(
            METHOD_FILES_SEARCH,
            &serde_json::json!({"workspace_id": "ws-404", "query": "x"}),
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);

    let error = core
        .call(
            METHOD_GIT_STAGE,
            &serde_json::json!({"workspace_id": "ws-404", "all": true}),
        )
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);
}

#[test]
fn files_delete_and_restore_trash_dispatch_and_validate_params() {
    use cob_server_protocol::DeleteFileResult;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("permanent.txt"), b"x").unwrap();
    std::fs::write(dir.path().join("trashed.txt"), b"y").unwrap();
    let core = Core::new();
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();

    let permanent: DeleteFileResult = serde_json::from_value(
        core.call(
            METHOD_FILES_DELETE,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "permanent.txt"
            }),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(permanent.ok);
    assert!(!permanent.recycled);
    assert!(!dir.path().join("permanent.txt").exists());

    let fs = LocalFs::new(dir.path()).unwrap();
    let trashed_response = core.call(
        METHOD_FILES_DELETE,
        &serde_json::json!({
            "workspace_id": info.id,
            "path": "trashed.txt",
            "trash": true
        }),
    );
    if fs.can_recycle() {
        let trashed: DeleteFileResult =
            serde_json::from_value(trashed_response.unwrap()).unwrap();
        assert!(trashed.ok);
        assert!(trashed.recycled);
        assert!(!dir.path().join("trashed.txt").exists());

        let restored: OperationResult = serde_json::from_value(
            core.call(
                METHOD_FILES_RESTORE_TRASH,
                &serde_json::json!({
                    "workspace_id": info.id,
                    "path": "trashed.txt"
                }),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(restored.ok);
        assert_eq!(std::fs::read(dir.path().join("trashed.txt")).unwrap(), b"y");
    } else {
        let error = trashed_response.unwrap_err();
        assert_eq!(error.code, ErrorCode::Unsupported);
        assert!(dir.path().join("trashed.txt").exists());
    }

    let missing = core
        .call(
            METHOD_FILES_RESTORE_TRASH,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "never.txt"
            }),
        )
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);

    let bad_delete = core
        .call(
            METHOD_FILES_DELETE,
            &serde_json::json!({
                "workspace_id": info.id,
                "path": "a.txt",
                "trash": "yes"
            }),
        )
        .unwrap_err();
    assert_eq!(bad_delete.code, ErrorCode::InvalidParams);
    let bad_restore = core
        .call(
            METHOD_FILES_RESTORE_TRASH,
            &serde_json::json!({"path": "a.txt"}),
        )
        .unwrap_err();
    assert_eq!(bad_restore.code, ErrorCode::InvalidParams);
    let missing_workspace = core
        .call(
            METHOD_FILES_RESTORE_TRASH,
            &serde_json::json!({"workspace_id": "ws-404", "path": "a.txt"}),
        )
        .unwrap_err();
    assert_eq!(missing_workspace.code, ErrorCode::NotFound);
}
