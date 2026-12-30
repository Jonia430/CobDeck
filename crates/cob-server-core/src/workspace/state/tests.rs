use super::super::Core;
use super::{
    EVENT_LOG_LIMIT, RecordPayload, TRANSFER_LIFECYCLE_LOG_LIMIT, TRANSFER_PROGRESS_LOG_LIMIT,
    WatchBatch, WorkspaceState, is_retained_lifecycle, is_retained_progress,
    transfer_event_identity,
};
use cob_server_protocol::{
    DownloadEventState, DownloadProgressEvent, FilesChangedPayload, GitStatusResult,
    TOPIC_FILES_CHANGED, TOPIC_FILES_DOWNLOAD_PROGRESS, TOPIC_FILES_UPLOAD_PROGRESS,
    TOPIC_GIT_CHANGED, UploadEventState, UploadProgressEvent,
};
use serde_json::Value;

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
    let records_of =
        |state: &WorkspaceState, predicate: fn(&RecordPayload) -> bool| -> Vec<(String, String)> {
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
    let progress_only = WorkspaceState::with_transfer_lifecycle_log_limit("ws-progress".into(), 1);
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
