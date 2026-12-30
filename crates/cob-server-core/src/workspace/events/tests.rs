use super::{Broadcast, CoreEvent, EVENT_QUEUE_LIMIT, LaggedEvents, RecordPayload};
use cob_server_protocol::{
    DownloadEventState, DownloadProgressEvent, TOPIC_FILES_CHANGED, TOPIC_FILES_DOWNLOAD_PROGRESS,
    TOPIC_FILES_UPLOAD_PROGRESS, UploadEventState, UploadProgressEvent,
};
use serde_json::Value;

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
