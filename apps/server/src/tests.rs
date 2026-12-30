mod routing;

use super::*;
use crate::jobs::{JobKind, PendingJob};
use cob_server_protocol::{
    AgentChangedEnvelope, AgentDiscoveryResult, AgentHealthDto, AgentListResult,
    AgentRespondResult, AgentSnapshot, HealthResult, HostDirResult, HostInfoResult,
    HostListDirsResult, METHOD_AGENT_DISCOVER, METHOD_AGENT_LIST, METHOD_AGENT_RESPOND,
    METHOD_AGENT_SEEN, METHOD_AGENT_SNAPSHOT, METHOD_EVENTS_SUBSCRIBE, METHOD_EVENTS_UNSUBSCRIBE,
    METHOD_FILES_FIND, METHOD_FILES_SEARCH, METHOD_GIT_LOG, METHOD_GIT_STATUS,
    METHOD_HOST_CANONICAL_DIR, METHOD_HOST_INFO, METHOD_HOST_LIST_DIRS, METHOD_SESSION_ACK,
    METHOD_SESSION_ATTACH, METHOD_SESSION_CLOSE, METHOD_SESSION_CREATE, METHOD_SESSION_DETACH,
    METHOD_SESSION_INPUT, METHOD_SESSION_LIST, METHOD_SESSION_RESIZE, METHOD_SESSION_SET_PALETTE,
    METHOD_TERMINAL_SNAPSHOT, OperationResult, SessionAttachMode, SessionAttachResult,
    SessionCreateParams, SessionCreateResult, SessionEventDto, SessionEventEnvelope, SessionInput,
    SessionInputParams, SessionListResult, TOPIC_SESSION_EVENT, TOPIC_TERMINAL_DELTA,
    TerminalDeltaEnvelope, TerminalFrame, TerminalFrameDelta, TerminalSnapshotEnvelope,
    TerminalSnapshotResult, UnsubscribeEventsResult,
};
use serde_json::{Value, json};
use std::io::Cursor;
use std::sync::mpsc;

fn config() -> ServerConfig {
    ServerConfig {
        server_version: "9.9.9".into(),
        platform: PlatformInfo {
            os: "linux".into(),
            arch: "x86_64".into(),
        },
        capabilities: vec![CAPABILITY_HEALTH.into(), CAPABILITY_ECHO.into()],
        heartbeat_interval: Duration::from_millis(100),
        session_idle_ttl_secs: DEFAULT_SESSION_IDLE_TTL_SECS,
    }
}

fn hello() -> ClientMessage {
    ClientMessage::Hello {
        protocol_version: PROTOCOL_VERSION,
        client_version: "0.2.4".into(),
        capabilities: vec![],
    }
}

fn messages(out: &[u8]) -> Vec<ServerMessage> {
    let mut reader = Cursor::new(out.to_vec());
    let mut result = Vec::new();
    while let Some(frame) = cob_server_protocol::read_frame(&mut reader).unwrap() {
        result.push(decode::<ServerMessage>(&frame).unwrap());
    }
    result
}

#[test]
fn handshake_then_health_and_echo() {
    let input = [
        hello(),
        ClientMessage::Request {
            id: 1,
            method: "health".into(),
            params: json!({}),
        },
        ClientMessage::Request {
            id: 2,
            method: "echo".into(),
            params: cob_server_protocol::echo_params(json!({"a": 1})),
        },
        ClientMessage::Goodbye,
    ];
    let mut wire = Vec::new();
    for message in &input {
        write_message(&mut wire, message).unwrap();
    }
    let mut output = Vec::new();
    run_blocking(&mut Cursor::new(wire), &mut output, config()).unwrap();
    let replies = messages(&output);
    assert_eq!(replies.len(), 4);
    match &replies[0] {
        ServerMessage::Welcome {
            protocol_version,
            server_version,
            platform,
            capabilities,
            heartbeat_interval_ms,
        } => {
            assert_eq!(*protocol_version, PROTOCOL_VERSION);
            assert_eq!(server_version, "9.9.9");
            assert_eq!(platform.os, "linux");
            assert_eq!(
                capabilities,
                &vec!["health".to_string(), "echo".to_string()]
            );
            assert_eq!(*heartbeat_interval_ms, 100);
        }
        other => panic!("expected welcome, got {other:?}"),
    }
    match &replies[1] {
        ServerMessage::Response {
            id: 1,
            result: Some(result),
            error: None,
        } => {
            let health: HealthResult = serde_json::from_value(result.clone()).unwrap();
            assert_eq!(health.status, "ok");
            assert_eq!(health.server_version, "9.9.9");
            assert_eq!(health.protocol_version, PROTOCOL_VERSION);
        }
        other => panic!("expected health response, got {other:?}"),
    }
    match &replies[2] {
        ServerMessage::Response {
            id: 2,
            result: Some(result),
            error: None,
        } => {
            assert_eq!(
                cob_server_protocol::echo_payload(result).unwrap(),
                json!({"a": 1})
            );
        }
        other => panic!("expected echo response, got {other:?}"),
    }
    assert_eq!(replies[3], ServerMessage::Goodbye);
}

#[test]
fn request_before_hello_is_rejected_and_closes() {
    let mut out = Vec::new();
    let mut connection = Connection::new(config());
    let progress = connection
        .on_message(
            ClientMessage::Request {
                id: 1,
                method: "health".into(),
                params: Value::Null,
            },
            &mut out,
        )
        .unwrap();
    assert_eq!(progress, Progress::Close);
    match &messages(&out)[0] {
        ServerMessage::Error { error } => assert_eq!(error.code, ErrorCode::HandshakeRequired),
        other => panic!("expected error, got {other:?}"),
    }
}

#[test]
fn protocol_mismatch_and_second_hello_abort() {
    let mut out = Vec::new();
    let mut connection = Connection::new(config());
    let progress = connection
        .on_message(
            ClientMessage::Hello {
                protocol_version: PROTOCOL_VERSION + 1,
                client_version: "x".into(),
                capabilities: vec![],
            },
            &mut out,
        )
        .unwrap();
    assert_eq!(progress, Progress::Close);
    match &messages(&out)[0] {
        ServerMessage::Error { error } => {
            assert_eq!(error.code, ErrorCode::UnsupportedProtocol)
        }
        other => panic!("expected error, got {other:?}"),
    }

    let mut out = Vec::new();
    let mut connection = Connection::new(config());
    assert_eq!(
        connection.on_message(hello(), &mut out).unwrap(),
        Progress::Continue
    );
    assert_eq!(
        connection.on_message(hello(), &mut out).unwrap(),
        Progress::Close
    );
    let replies = messages(&out);
    assert!(
        matches!(&replies[1], ServerMessage::Error { error } if error.code == ErrorCode::AlreadyInitialized)
    );
}

#[test]
fn unknown_method_and_missing_echo_payload_use_structured_errors() {
    let mut out = Vec::new();
    let mut connection = Connection::new(config());
    connection.on_message(hello(), &mut out).unwrap();
    connection
        .on_message(
            ClientMessage::Request {
                id: 3,
                method: "nope".into(),
                params: json!({}),
            },
            &mut out,
        )
        .unwrap();
    connection
        .on_message(
            ClientMessage::Request {
                id: 4,
                method: "echo".into(),
                params: json!({}),
            },
            &mut out,
        )
        .unwrap();
    let replies = messages(&out);
    match &replies[1] {
        ServerMessage::Response {
            id: 3,
            error: Some(error),
            ..
        } => {
            assert_eq!(error.code, ErrorCode::UnknownMethod);
        }
        other => panic!("expected error response, got {other:?}"),
    }
    match &replies[2] {
        ServerMessage::Response {
            id: 4,
            error: Some(error),
            ..
        } => {
            assert_eq!(error.code, ErrorCode::InvalidParams);
        }
        other => panic!("expected error response, got {other:?}"),
    }
}

#[test]
fn heartbeat_pings_and_closes_when_pongs_stop() {
    let mut out = Vec::new();
    let mut connection = Connection::new(config());
    connection.on_message(hello(), &mut out).unwrap();
    let start = Instant::now();
    // First tick after the interval sends a ping.
    connection
        .on_tick(start + Duration::from_millis(100), &mut out)
        .unwrap();
    let replies = messages(&out);
    let ping_id = match replies.last().unwrap() {
        ServerMessage::Ping { id } => *id,
        other => panic!("expected ping, got {other:?}"),
    };
    // A wrong pong does not clear the outstanding ping.
    connection
        .on_message(ClientMessage::Pong { id: ping_id + 1 }, &mut out)
        .unwrap();
    assert_eq!(connection.awaiting_pong, Some(ping_id));
    // Correct pong clears it.
    connection
        .on_message(ClientMessage::Pong { id: ping_id }, &mut out)
        .unwrap();
    assert_eq!(connection.awaiting_pong, None);
    // Send another ping and let it time out.
    connection
        .on_tick(start + Duration::from_millis(300), &mut out)
        .unwrap();
    let progress = connection
        .on_tick(
            start + Duration::from_millis(300) + Duration::from_millis(300),
            &mut out,
        )
        .unwrap();
    assert_eq!(progress, Progress::Close);
    let replies = messages(&out);
    match replies.last().unwrap() {
        ServerMessage::Error { error } => assert_eq!(error.code, ErrorCode::HeartbeatTimeout),
        other => panic!("expected heartbeat timeout, got {other:?}"),
    }
}

fn event_titles(out: &[u8]) -> Vec<(String, u64)> {
    messages(out)
        .into_iter()
        .filter_map(|message| match message {
            ServerMessage::Event { topic, seq, .. } => Some((topic, seq)),
            _ => None,
        })
        .collect()
}

#[test]
fn topic_filter_merges_and_matches() {
    let mut filter = TopicFilter::default();
    assert!(!filter.matches(cob_server_protocol::TOPIC_FILES_CHANGED));
    filter.merge(vec![cob_server_protocol::TOPIC_FILES_CHANGED.to_string()]);
    assert!(filter.matches(cob_server_protocol::TOPIC_FILES_CHANGED));
    assert!(!filter.matches(cob_server_protocol::TOPIC_GIT_CHANGED));
    filter.merge(vec![cob_server_protocol::TOPIC_GIT_CHANGED.to_string()]);
    assert!(filter.matches(cob_server_protocol::TOPIC_FILES_CHANGED));
    assert!(filter.matches(cob_server_protocol::TOPIC_GIT_CHANGED));
    filter.merge(Vec::new());
    assert!(filter.matches("anything"));

    // Unsubscribing one topic from the catch-all filter excludes it and
    // keeps other (including future) topics; re-subscribing restores it.
    let (removed, empty) =
        filter.remove(&[cob_server_protocol::TOPIC_FILES_CHANGED.to_string()]);
    assert_eq!(
        removed,
        vec![cob_server_protocol::TOPIC_FILES_CHANGED.to_string()]
    );
    assert!(!empty);
    assert!(!filter.matches(cob_server_protocol::TOPIC_FILES_CHANGED));
    assert!(filter.matches(cob_server_protocol::TOPIC_GIT_CHANGED));
    assert!(filter.matches(cob_server_protocol::TOPIC_EVENTS_LAGGED));
    filter.merge(vec![cob_server_protocol::TOPIC_FILES_CHANGED.to_string()]);
    assert!(filter.matches(cob_server_protocol::TOPIC_FILES_CHANGED));

    // In explicit mode removing the last topic empties the filter.
    let mut explicit = TopicFilter::default();
    explicit.merge(vec![cob_server_protocol::TOPIC_GIT_CHANGED.to_string()]);
    let (removed, empty) =
        explicit.remove(&[cob_server_protocol::TOPIC_FILES_CHANGED.to_string()]);
    assert!(removed.is_empty());
    assert!(!empty);
    let (removed, empty) =
        explicit.remove(&[cob_server_protocol::TOPIC_GIT_CHANGED.to_string()]);
    assert_eq!(
        removed,
        vec![cob_server_protocol::TOPIC_GIT_CHANGED.to_string()]
    );
    assert!(empty);
}

#[test]
fn unsubscribe_topics_keeps_remaining_filter_and_releases_when_empty() {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(Core::new());
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let mut connection = Connection::with_core(config(), core);
    let mut out = Vec::new();
    connection.on_message(hello(), &mut out).unwrap();
    let subscribe = connection
        .handle_request(
            1,
            METHOD_EVENTS_SUBSCRIBE,
            &json!({
                "workspace_id": info.id,
                "topics": [
                    cob_server_protocol::TOPIC_FILES_CHANGED,
                    cob_server_protocol::TOPIC_GIT_CHANGED,
                ],
            }),
        )
        .expect("subscribe response");
    assert!(matches!(
        subscribe,
        ServerMessage::Response { error: None, .. }
    ));

    let partial = connection
        .handle_request(
            2,
            METHOD_EVENTS_UNSUBSCRIBE,
            &json!({
                "workspace_id": info.id,
                "topics": [cob_server_protocol::TOPIC_FILES_CHANGED],
            }),
        )
        .expect("unsubscribe response");
    match partial {
        ServerMessage::Response {
            result: Some(value),
            error: None,
            ..
        } => {
            let result: UnsubscribeEventsResult = serde_json::from_value(value).unwrap();
            assert!(!result.unsubscribed);
            assert_eq!(
                result.removed_topics,
                vec![cob_server_protocol::TOPIC_FILES_CHANGED.to_string()]
            );
        }
        other => panic!("expected unsubscribe response, got {other:?}"),
    }
    assert!(connection.events_rx.is_some());
    let filter = connection.subscriptions.get(&info.id).unwrap();
    assert!(!filter.matches(cob_server_protocol::TOPIC_FILES_CHANGED));
    assert!(filter.matches(cob_server_protocol::TOPIC_GIT_CHANGED));

    let last = connection
        .handle_request(
            3,
            METHOD_EVENTS_UNSUBSCRIBE,
            &json!({
                "workspace_id": info.id,
                "topics": [cob_server_protocol::TOPIC_GIT_CHANGED],
            }),
        )
        .expect("unsubscribe response");
    match last {
        ServerMessage::Response {
            result: Some(value),
            error: None,
            ..
        } => {
            let result: UnsubscribeEventsResult = serde_json::from_value(value).unwrap();
            assert!(result.unsubscribed);
            assert_eq!(
                result.removed_topics,
                vec![cob_server_protocol::TOPIC_GIT_CHANGED.to_string()]
            );
        }
        other => panic!("expected unsubscribe response, got {other:?}"),
    }
    assert!(connection.subscriptions.is_empty());
    assert!(connection.events_rx.is_none());
}

#[test]
fn lagged_notice_writes_event_for_subscribed_workspace() {
    let mut connection = Connection::new(config());
    let mut filter = TopicFilter::default();
    filter.merge(Vec::new());
    connection.subscriptions.insert("ws-1".into(), filter);
    let mut out = Vec::new();
    connection
        .write_drain(
            &mut out,
            EventDrain {
                events: Vec::new(),
                lagged: vec![
                    LaggedEvents {
                        workspace_id: "ws-1".into(),
                        dropped: 7,
                        seq: 42,
                    },
                    LaggedEvents {
                        workspace_id: "ws-other".into(),
                        dropped: 3,
                        seq: 9,
                    },
                ],
            },
        )
        .unwrap();
    let replies = messages(&out);
    assert_eq!(replies.len(), 1);
    match &replies[0] {
        ServerMessage::Event {
            topic,
            seq,
            payload,
        } => {
            assert_eq!(topic, TOPIC_EVENTS_LAGGED);
            assert_eq!(*seq, 42);
            let payload: EventsLaggedPayload = serde_json::from_value(payload.clone()).unwrap();
            assert_eq!(
                payload,
                EventsLaggedPayload {
                    workspace_id: "ws-1".into(),
                    dropped: 7,
                    seq: 42,
                }
            );
        }
        other => panic!("expected lagged event, got {other:?}"),
    }
}

#[test]
fn subscriptions_filter_topics_and_broadcast_to_multiple_connections() {
    let dir = tempfile::tempdir().unwrap();
    let core = Arc::new(Core::new());
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let mut config = config();
    config.heartbeat_interval = Duration::from_secs(60);
    let mut files_only = Connection::with_core(config.clone(), core.clone());
    let mut all_topics = Connection::with_core(config, core);
    let mut files_out = Vec::new();
    let mut all_out = Vec::new();
    files_only.on_message(hello(), &mut files_out).unwrap();
    all_topics.on_message(hello(), &mut all_out).unwrap();

    let subscribe_files = files_only
        .handle_request(
            1,
            METHOD_EVENTS_SUBSCRIBE,
            &json!({
                "workspace_id": info.id,
                "topics": [cob_server_protocol::TOPIC_FILES_CHANGED],
            }),
        )
        .expect("subscribe response");
    assert!(matches!(
        subscribe_files,
        ServerMessage::Response { error: None, .. }
    ));
    let subscribe_all = all_topics
        .handle_request(
            1,
            METHOD_EVENTS_SUBSCRIBE,
            &json!({ "workspace_id": info.id }),
        )
        .expect("subscribe response");
    assert!(matches!(
        subscribe_all,
        ServerMessage::Response { error: None, .. }
    ));

    std::fs::write(dir.path().join("event.txt"), "x").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        files_only.poll_events(&mut files_out).unwrap();
        all_topics.poll_events(&mut all_out).unwrap();
        let file_events = event_titles(&files_out);
        let all_events = event_titles(&all_out);
        let all_seen = all_events
            .iter()
            .any(|(topic, _)| topic == cob_server_protocol::TOPIC_FILES_CHANGED)
            && all_events
                .iter()
                .any(|(topic, _)| topic == cob_server_protocol::TOPIC_GIT_CHANGED);
        if !file_events.is_empty() && all_seen {
            break;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for events: files={file_events:?} all={all_events:?}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let file_events = event_titles(&files_out);
    assert!(
        file_events
            .iter()
            .all(|(topic, _)| topic == cob_server_protocol::TOPIC_FILES_CHANGED)
    );
    let all_topic_names: HashSet<String> = event_titles(&all_out)
        .into_iter()
        .map(|(topic, _)| topic)
        .collect();
    assert!(all_topic_names.contains(cob_server_protocol::TOPIC_FILES_CHANGED));
    assert!(all_topic_names.contains(cob_server_protocol::TOPIC_GIT_CHANGED));

    // Unsubscribing removes the workspace and drops the event stream once
    // the connection has no subscriptions left.
    let unsubscribe = files_only
        .handle_request(
            2,
            METHOD_EVENTS_UNSUBSCRIBE,
            &json!({ "workspace_id": info.id }),
        )
        .expect("unsubscribe response");
    match unsubscribe {
        ServerMessage::Response {
            result: Some(value),
            error: None,
            ..
        } => {
            let result: UnsubscribeEventsResult = serde_json::from_value(value).unwrap();
            assert!(result.unsubscribed);
        }
        other => panic!("expected unsubscribe response, got {other:?}"),
    }
    assert!(files_only.subscriptions.is_empty());
    assert!(files_only.events_rx.is_none());
    assert!(all_topics.events_rx.is_some());

    let repeat = files_only
        .handle_request(
            3,
            METHOD_EVENTS_UNSUBSCRIBE,
            &json!({ "workspace_id": info.id }),
        )
        .expect("unsubscribe response");
    match repeat {
        ServerMessage::Response {
            result: Some(value),
            error: None,
            ..
        } => {
            let result: UnsubscribeEventsResult = serde_json::from_value(value).unwrap();
            assert!(!result.unsubscribed);
        }
        other => panic!("expected unsubscribe response, got {other:?}"),
    }
}

fn config_with_heartbeat(heartbeat: Duration) -> ServerConfig {
    ServerConfig {
        heartbeat_interval: heartbeat,
        ..config()
    }
}

fn write_search_fixture(root: &std::path::Path, buckets: usize, files_per_bucket: usize) {
    for bucket in 0..buckets {
        let dir = root.join(format!("bucket{bucket:03}"));
        std::fs::create_dir_all(&dir).unwrap();
        for file in 0..files_per_bucket {
            std::fs::write(
                dir.join(format!("file{file:03}.txt")),
                "alpha beta gamma delta epsilon\n",
            )
            .unwrap();
        }
    }
    std::fs::write(root.join("target.txt"), "needle marker\n").unwrap();
}

/// Poll `on_tick` until every pending background job wrote its response.
/// Bounded so a stalled worker fails the test instead of hanging.
fn wait_for_jobs<W: Write>(connection: &mut Connection, out: &mut W) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !connection.pending.is_empty() {
        connection.on_tick(Instant::now(), out).unwrap();
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for {} background job(s)",
                connection.pending.len()
            );
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn response_index(replies: &[ServerMessage], id: u64) -> Option<usize> {
    replies.iter().position(|message| {
        matches!(
            message,
            ServerMessage::Response { id: response_id, .. } if *response_id == id
        )
    })
}

fn assert_registry_empty(registry: &CancelRegistry) {
    registry.assert_empty();
}

#[test]
fn files_search_and_find_use_shared_cancel_registry() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("hit.txt"), "needle\n").unwrap();
    let core = Arc::new(Core::new());
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let registry = CancelRegistry::new();
    let mut connection =
        Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core);
    connection.set_cancel_registry(registry.clone());
    let mut out = Vec::new();
    connection.on_message(hello(), &mut out).unwrap();

    // A cancel recorded before the request registers stops the walk.
    registry.cancel(7);
    connection
        .on_message(
            ClientMessage::Request {
                id: 7,
                method: METHOD_FILES_SEARCH.into(),
                params: json!({"workspace_id": info.id, "query": "needle"}),
            },
            &mut out,
        )
        .unwrap();
    // Cancelling an unknown id does not disturb the connection, and the
    // early entry is discarded once the transport delivers the Cancel.
    registry.cancel(404);
    connection
        .on_message(ClientMessage::Cancel { id: 404 }, &mut out)
        .unwrap();
    connection
        .on_message(
            ClientMessage::Request {
                id: 8,
                method: "health".into(),
                params: json!({}),
            },
            &mut out,
        )
        .unwrap();
    connection
        .on_message(
            ClientMessage::Request {
                id: 9,
                method: METHOD_FILES_FIND.into(),
                params: json!({"workspace_id": info.id, "query": "hit"}),
            },
            &mut out,
        )
        .unwrap();
    wait_for_jobs(&mut connection, &mut out);
    let replies = messages(&out);
    let search_index = response_index(&replies, 7).expect("search response");
    match &replies[search_index] {
        ServerMessage::Response {
            id: 7,
            result: None,
            error: Some(error),
        } => assert_eq!(error.code, ErrorCode::Cancelled),
        other => panic!("expected cancelled error, got {other:?}"),
    }
    let health_index = response_index(&replies, 8).expect("health response");
    assert!(matches!(
        &replies[health_index],
        ServerMessage::Response {
            id: 8,
            error: None,
            ..
        }
    ));
    let find_index = response_index(&replies, 9).expect("find response");
    match &replies[find_index] {
        ServerMessage::Response {
            id: 9,
            result: Some(value),
            error: None,
        } => {
            let result: cob_server_protocol::FilesFindResult =
                serde_json::from_value(value.clone()).unwrap();
            assert!(result.hits.iter().any(|hit| hit.path == "hit.txt"));
        }
        other => panic!("expected find response, got {other:?}"),
    }
    assert_eq!(
        replies
            .iter()
            .filter(|message| matches!(message, ServerMessage::Response { .. }))
            .count(),
        3
    );
    assert_registry_empty(&registry);
}

#[test]
fn core_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Core>();
}

#[test]
fn search_runs_in_background_while_health_and_ping_are_answered() {
    let dir = tempfile::tempdir().unwrap();
    write_search_fixture(dir.path(), 60, 50);
    let core = Arc::new(Core::new());
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let registry = CancelRegistry::new();
    let mut connection =
        Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core);
    connection.set_cancel_registry(registry.clone());
    let mut out = Vec::new();
    connection.on_message(hello(), &mut out).unwrap();

    // Start a long search over an absent token: it is handed to a worker
    // and the connection loop returns without waiting for it.
    connection
        .on_message(
            ClientMessage::Request {
                id: 20,
                method: METHOD_FILES_SEARCH.into(),
                params: json!({
                    "workspace_id": info.id,
                    "query": "zzz_absent_token",
                }),
            },
            &mut out,
        )
        .unwrap();
    assert_eq!(connection.pending.len(), 1);
    assert!(response_index(&messages(&out), 20).is_none());

    // While the search is pending, ping and health are answered right away.
    connection
        .on_message(ClientMessage::Ping { id: 55 }, &mut out)
        .unwrap();
    connection
        .on_message(
            ClientMessage::Request {
                id: 21,
                method: "health".into(),
                params: json!({}),
            },
            &mut out,
        )
        .unwrap();
    let replies = messages(&out);
    assert!(
        replies
            .iter()
            .any(|message| matches!(message, ServerMessage::Pong { id: 55 }))
    );
    let health_index = response_index(&replies, 21).expect("health response");
    if let Some(search_index) = response_index(&replies, 20) {
        assert!(
            health_index < search_index,
            "health must be written before the search response"
        );
    }

    wait_for_jobs(&mut connection, &mut out);
    let replies = messages(&out);
    let health_index = response_index(&replies, 21).expect("health response");
    let search_index = response_index(&replies, 20).expect("search response");
    assert!(health_index < search_index);
    match &replies[search_index] {
        ServerMessage::Response {
            id: 20,
            result: Some(value),
            error: None,
        } => {
            let result: cob_server_protocol::FilesSearchResult =
                serde_json::from_value(value.clone()).unwrap();
            assert!(result.hits.is_empty());
            assert!(result.files_scanned > 0);
        }
        other => panic!("expected search response, got {other:?}"),
    }
    assert_registry_empty(&registry);

    // A pending search cancelled from another thread reports cancelled
    // and clears its registry entry.
    connection
        .on_message(
            ClientMessage::Request {
                id: 22,
                method: METHOD_FILES_SEARCH.into(),
                params: json!({
                    "workspace_id": info.id,
                    "query": "zzz_absent_token",
                }),
            },
            &mut out,
        )
        .unwrap();
    registry.cancel(22);
    wait_for_jobs(&mut connection, &mut out);
    let replies = messages(&out);
    let cancel_index = response_index(&replies, 22).expect("cancelled response");
    match &replies[cancel_index] {
        ServerMessage::Response {
            id: 22,
            result: None,
            error: Some(error),
        } => assert_eq!(error.code, ErrorCode::Cancelled),
        other => panic!("expected cancelled error, got {other:?}"),
    }
    assert_registry_empty(&registry);
}

#[test]
fn concurrent_searches_write_responses_with_their_own_ids() {
    let dir = tempfile::tempdir().unwrap();
    write_search_fixture(dir.path(), 30, 30);
    let core = Arc::new(Core::new());
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let registry = CancelRegistry::new();
    let mut connection =
        Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core);
    connection.set_cancel_registry(registry.clone());
    let mut out = Vec::new();
    connection.on_message(hello(), &mut out).unwrap();

    let requests = [
        (
            30,
            METHOD_FILES_SEARCH,
            json!({"workspace_id": info.id, "query": "needle marker"}),
        ),
        (
            31,
            METHOD_FILES_FIND,
            json!({"workspace_id": info.id, "query": "target"}),
        ),
        (
            32,
            METHOD_FILES_SEARCH,
            json!({"workspace_id": info.id, "query": "zzz_absent_token"}),
        ),
    ];
    for (id, method, params) in &requests {
        connection
            .on_message(
                ClientMessage::Request {
                    id: *id,
                    method: (*method).into(),
                    params: params.clone(),
                },
                &mut out,
            )
            .unwrap();
    }
    wait_for_jobs(&mut connection, &mut out);
    let replies = messages(&out);
    for (id, method, _) in &requests {
        let index = response_index(&replies, *id).expect("search response");
        match (*method, &replies[index]) {
            (
                METHOD_FILES_SEARCH,
                ServerMessage::Response {
                    result: Some(value),
                    error: None,
                    ..
                },
            ) => {
                let result: cob_server_protocol::FilesSearchResult =
                    serde_json::from_value(value.clone()).unwrap();
                if *id == 30 {
                    assert!(result.hits.iter().any(|hit| hit.path == "target.txt"));
                } else {
                    assert!(result.hits.is_empty());
                }
            }
            (
                METHOD_FILES_FIND,
                ServerMessage::Response {
                    result: Some(value),
                    error: None,
                    ..
                },
            ) => {
                let result: cob_server_protocol::FilesFindResult =
                    serde_json::from_value(value.clone()).unwrap();
                assert!(result.hits.iter().any(|hit| hit.path == "target.txt"));
            }
            other => panic!("unexpected response for id {id}: {other:?}"),
        }
    }
    assert_registry_empty(&registry);
}

#[test]
fn late_worker_preserves_reused_request_id() {
    let registry = CancelRegistry::new();
    let old = registry.register(41);
    registry.cancel(41);
    registry.finish(41);
    let current = registry.register(41);
    registry.finish_worker(41, &old);
    registry.cancel(41);
    assert!(current.is_cancelled());
    registry.finish_worker(41, &current);
    assert_registry_empty(&registry);
}

#[test]
fn pending_git_cancel_writes_once_and_ignores_late_results() {
    // Controlled channels make both late-result orderings deterministic.
    for kind in [JobKind::GitQuery, JobKind::AgentDiscovery] {
        for send_before_cancel in [false, true] {
            let registry = CancelRegistry::new();
            let token = registry.register(41);
            let (tx, rx) = mpsc::channel();
            let mut jobs = PendingJobs::default();
            jobs.push(PendingJob {
                id: 41,
                kind,
                receiver: rx,
            });
            let mut out = Vec::new();
            if send_before_cancel {
                tx.send(Ok(json!({"stale": true}))).unwrap();
            }
            registry.cancel(41);
            assert!(token.is_cancelled());
            assert!(jobs.cancel(41, &registry, &mut out).unwrap());
            assert!(jobs.is_empty());
            assert_registry_empty(&registry);

            let replies = messages(&out);
            assert_eq!(replies.len(), 1);
            match &replies[0] {
                ServerMessage::Response {
                    id: 41,
                    result: None,
                    error: Some(error),
                } => assert_eq!(error.code, ErrorCode::Cancelled),
                other => panic!("expected cancelled response, got {other:?}"),
            }

            // A result sent after the cancelled response has nowhere to go.
            if !send_before_cancel {
                assert!(tx.send(Ok(json!({"late": true}))).is_err());
            }
            jobs.drain_ready(&mut out).unwrap();
            assert_eq!(messages(&out).len(), 1);
            assert!(jobs.is_empty());
            assert_registry_empty(&registry);

            // A pending search is left to its cooperatively cancelled
            // worker; unknown ids are a no-op.
            let _search_token = registry.register(42);
            let (_search_tx, search_rx) = mpsc::channel();
            jobs.push(PendingJob {
                id: 42,
                kind: JobKind::Search,
                receiver: search_rx,
            });
            assert!(!jobs.cancel(42, &registry, &mut out).unwrap());
            assert_eq!(jobs.len(), 1);
            assert!(!jobs.cancel(999, &registry, &mut out).unwrap());
            assert_eq!(messages(&out).len(), 1);
            registry.finish(42);
            assert_registry_empty(&registry);
        }
    }
}

#[test]
fn connection_cancels_pending_git_query_while_health_and_ping_are_answered() {
    let registry = CancelRegistry::new();
    let mut connection = Connection::new(config_with_heartbeat(Duration::from_secs(60)));
    connection.set_cancel_registry(registry.clone());
    let mut out = Vec::new();
    connection.on_message(hello(), &mut out).unwrap();

    // Install a pending Git query backed by a test-controlled channel, in
    // the same shape `spawn_git_query` produces.
    let token = connection.cancel_registry.register(70);
    let (tx, rx) = mpsc::channel();
    connection.pending.push(PendingJob {
        id: 70,
        kind: JobKind::GitQuery,
        receiver: rx,
    });
    let now = Instant::now();
    assert!(
        connection.next_tick_in(now) <= PENDING_POLL_INTERVAL,
        "pending jobs must cap the wait at 10ms"
    );

    // Health and ping are answered while the Git query stays pending.
    connection
        .on_message(ClientMessage::Ping { id: 55 }, &mut out)
        .unwrap();
    connection
        .on_message(
            ClientMessage::Request {
                id: 71,
                method: "health".into(),
                params: json!({}),
            },
            &mut out,
        )
        .unwrap();
    let replies = messages(&out);
    assert!(
        replies
            .iter()
            .any(|message| matches!(message, ServerMessage::Pong { id: 55 }))
    );
    let health = response_index(&replies, 71).expect("health response");
    assert!(matches!(
        &replies[health],
        ServerMessage::Response {
            id: 71,
            error: None,
            ..
        }
    ));
    assert!(response_index(&replies, 70).is_none());
    assert_eq!(connection.pending.len(), 1);

    // The reader thread flips the token when it decodes Cancel; the loop
    // must answer Cancelled immediately and drop the job.
    registry.cancel(70);
    assert!(token.is_cancelled());
    connection
        .on_message(ClientMessage::Cancel { id: 70 }, &mut out)
        .unwrap();
    let replies = messages(&out);
    let cancelled = response_index(&replies, 70).expect("cancelled response");
    match &replies[cancelled] {
        ServerMessage::Response {
            id: 70,
            result: None,
            error: Some(error),
        } => assert_eq!(error.code, ErrorCode::Cancelled),
        other => panic!("expected cancelled error, got {other:?}"),
    }
    assert!(connection.pending.is_empty());
    assert_registry_empty(&registry);
    assert!(connection.next_tick_in(Instant::now()) > PENDING_POLL_INTERVAL);

    // The worker finishes the query afterwards; its result is dropped and
    // no second response is ever written.
    assert!(tx.send(Ok(json!({"late": true}))).is_err());
    connection.on_tick(Instant::now(), &mut out).unwrap();
    assert_eq!(
        messages(&out)
            .iter()
            .filter(|message| matches!(message, ServerMessage::Response { id: 70, .. }))
            .count(),
        1
    );
    assert_eq!(messages(&out).len(), replies.len());

    // Cancelling an unknown or already completed synchronous id stays a
    // no-op and cleans up any early entry.
    registry.cancel(999);
    connection
        .on_message(ClientMessage::Cancel { id: 999 }, &mut out)
        .unwrap();
    registry.cancel(71);
    connection
        .on_message(ClientMessage::Cancel { id: 71 }, &mut out)
        .unwrap();
    assert_eq!(messages(&out).len(), replies.len());
    assert_registry_empty(&registry);
}

#[test]
fn precancelled_git_query_returns_cancelled_without_running() {
    let core = Arc::new(Core::new());
    let registry = CancelRegistry::new();
    let mut connection =
        Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core);
    connection.set_cancel_registry(registry.clone());
    let mut out = Vec::new();
    connection.on_message(hello(), &mut out).unwrap();

    // No workspace is open: running the query would fail with NotFound.
    // Remembering the cancel before the request must short-circuit it.
    registry.cancel(11);
    connection
        .on_message(
            ClientMessage::Request {
                id: 11,
                method: METHOD_GIT_STATUS.into(),
                params: json!({"workspace_id": "missing-workspace"}),
            },
            &mut out,
        )
        .unwrap();
    wait_for_jobs(&mut connection, &mut out);
    let replies = messages(&out);
    let index = response_index(&replies, 11).expect("git status response");
    match &replies[index] {
        ServerMessage::Response {
            id: 11,
            result: None,
            error: Some(error),
        } => assert_eq!(error.code, ErrorCode::Cancelled),
        other => panic!("expected cancelled error, got {other:?}"),
    }
    assert_eq!(
        replies
            .iter()
            .filter(|message| matches!(message, ServerMessage::Response { .. }))
            .count(),
        1
    );
    assert_registry_empty(&registry);
}

fn run_git(root: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn keyed_push_survives_disconnect_and_matches_remote() {
    use cob_server_protocol::{METHOD_GIT_PUSH, METHOD_GIT_PUSH_STATUS};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run_git(root, &["init", "-b", "main"]);
    run_git(
        root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "--allow-empty",
            "-m",
            "first",
        ],
    );
    run_git(root, &["init", "--bare", "remote.git"]);
    run_git(root, &["remote", "add", "origin", "remote.git"]);
    run_git(root, &["config", "core.hooksPath", ".git/hooks"]);
    let hook = root.join(".git/hooks/pre-push");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        r#"#!/bin/sh
if test ! -f retry; then
    test "$GIT_TERMINAL_PROMPT" = 0 || exit 1
    export GIT_ASKPASS='sh .git/test-askpass'
    printf 'protocol=https\nhost=example.invalid\nusername=test\n\n' |
        git -c credential.helper= credential fill | grep -q '^password=fixture-secret$' || exit 1
    echo 'fatal: Authentication failed for https://test:fixture-secret@example.invalid' >&2
    exit 1
fi
touch entered
i=0
while test ! -f release; do
    i=$((i+1))
    test $i -lt 150 || exit 1
    sleep .1
done
"#,
    )
    .unwrap();
    std::fs::write(root.join(".git/test-askpass"), "echo fixture-secret\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let core = Arc::new(Core::new());
    let info = core.open_workspace(&root.to_string_lossy()).unwrap();
    let connect = || {
        let mut c =
            Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core.clone());
        c.on_message(hello(), &mut Vec::new()).unwrap();
        c
    };
    let params = json!({"workspace_id":info.id,"idempotency_key":"disconnect"});
    let denied = core.call(METHOD_GIT_PUSH, &params).unwrap_err();
    assert_eq!(denied.code, ErrorCode::PermissionDenied);
    let status = core.call(METHOD_GIT_PUSH_STATUS, &params).unwrap();
    assert_eq!(status["phase"], "failed");
    assert!(!format!("{denied:?} {status}").contains("fixture-secret"));
    std::fs::write(root.join("retry"), "").unwrap();
    let mut first = connect();
    assert!(first.handle_request(1, METHOD_GIT_PUSH, &params).is_none());
    let deadline = Instant::now() + Duration::from_secs(20);
    while !root.join("entered").exists() {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            core.call(METHOD_GIT_PUSH_STATUS, &params)
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(first);
    let mut second = connect();
    assert_eq!(
        request_ok(&mut second, 2, METHOD_GIT_PUSH_STATUS, params.clone())["phase"],
        "connecting"
    );
    std::fs::write(root.join("release"), "").unwrap();
    loop {
        let status = request_ok(&mut second, 3, METHOD_GIT_PUSH_STATUS, params.clone());
        assert!(status["error"].is_null(), "{status}");
        if status["phase"] == "succeeded" {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let rev = |path: &std::path::Path, reference: &str| {
        std::process::Command::new("git")
            .current_dir(path)
            .args(["rev-parse", reference])
            .output()
            .unwrap()
            .stdout
    };
    let head = rev(root, "HEAD");
    assert!(!head.is_empty());
    assert_eq!(head, rev(&root.join("remote.git"), "refs/heads/main"));
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    assert_eq!(core.call(METHOD_GIT_PUSH, &params).unwrap()["ok"], true);
}

#[test]
fn shared_git_fifo_bounds_cancels_and_drops_disconnected_writes() {
    let dir = tempfile::tempdir().unwrap();
    run_git(dir.path(), &["init"]);
    for name in ["cancelled", "disconnected", "kept"] {
        std::fs::write(dir.path().join(name), name).unwrap();
    }
    let core = Arc::new(Core::new());
    let info = core.open_workspace(&dir.path().to_string_lossy()).unwrap();
    let connect = || {
        let mut c =
            Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core.clone());
        c.on_message(hello(), &mut Vec::new()).unwrap();
        c
    };
    let mut first = connect();
    let mut second = connect();
    let stage = |id, name: &str| ClientMessage::Request {
        id,
        method: cob_server_protocol::METHOD_GIT_STAGE.into(),
        params: json!({"workspace_id":info.id, "paths":[name], "all":false}),
    };
    // Pause the single worker at completion of a failed operation.
    let (entered, ready) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    core.enqueue_git_write(
        cob_server_protocol::METHOD_GIT_STAGE,
        &Value::Null,
        Arc::default(),
        move |result| {
            entered.send(result.is_err()).unwrap();
            let _ = gate.recv_timeout(Duration::from_secs(15));
        },
    )
    .unwrap();
    assert!(ready.recv_timeout(Duration::from_secs(5)).unwrap());
    let mut out = Vec::new();
    first.on_message(stage(1, "cancelled"), &mut out).unwrap();
    for id in 2..=32 {
        second
            .on_message(stage(id, "disconnected"), &mut out)
            .unwrap();
    }
    assert!(out.is_empty());
    first.on_message(stage(33, "kept"), &mut out).unwrap();
    first
        .on_message(ClientMessage::Cancel { id: 1 }, &mut out)
        .unwrap();
    first.on_message(stage(34, "kept"), &mut out).unwrap();
    assert_eq!(first.pending.len(), 1);
    drop(second);
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !first.pending.is_empty() {
        assert!(Instant::now() < deadline);
        first.on_tick(Instant::now(), &mut out).unwrap();
        std::thread::yield_now();
    }
    let replies = messages(&out);
    assert!(
        matches!(
            replies.as_slice(),
            [
                ServerMessage::Response {
                    id: 33,
                    error: Some(ProtocolError {
                        code: ErrorCode::Conflict,
                        ..
                    }),
                    ..
                },
                ServerMessage::Response {
                    id: 1,
                    error: Some(ProtocolError {
                        code: ErrorCode::Cancelled,
                        ..
                    }),
                    ..
                },
                ServerMessage::Response {
                    id: 34,
                    error: None,
                    ..
                }
            ]
        ),
        "{replies:?}"
    );
    let index = std::process::Command::new("git")
        .current_dir(dir.path())
        .arg("ls-files")
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(index.stdout).unwrap().trim(), "kept");
}

#[test]
fn git_status_and_log_run_in_background_and_serve_health() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run_git(root, &["init"]);
    run_git(root, &["config", "user.email", "test@example.com"]);
    run_git(root, &["config", "user.name", "Test"]);
    run_git(root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
    run_git(root, &["add", "tracked.txt"]);
    run_git(root, &["commit", "-m", "initial"]);
    std::fs::write(root.join("tracked.txt"), "one\ntwo\n").unwrap();
    std::fs::write(root.join("untracked.txt"), "new\n").unwrap();

    let core = Arc::new(Core::new());
    let info = core.open_workspace(&root.to_string_lossy()).unwrap();
    let registry = CancelRegistry::new();
    let mut connection =
        Connection::with_core(config_with_heartbeat(Duration::from_secs(60)), core);
    connection.set_cancel_registry(registry.clone());
    let mut out = Vec::new();
    connection.on_message(hello(), &mut out).unwrap();

    connection
        .on_message(
            ClientMessage::Request {
                id: 50,
                method: METHOD_GIT_STATUS.into(),
                params: json!({"workspace_id": info.id}),
            },
            &mut out,
        )
        .unwrap();
    connection
        .on_message(
            ClientMessage::Request {
                id: 51,
                method: METHOD_GIT_LOG.into(),
                params: json!({"workspace_id": info.id, "limit": 5}),
            },
            &mut out,
        )
        .unwrap();
    // While Git runs off-thread, ping and health are answered immediately.
    connection
        .on_message(ClientMessage::Ping { id: 56 }, &mut out)
        .unwrap();
    connection
        .on_message(
            ClientMessage::Request {
                id: 52,
                method: "health".into(),
                params: json!({}),
            },
            &mut out,
        )
        .unwrap();
    wait_for_jobs(&mut connection, &mut out);
    let replies = messages(&out);
    assert!(
        replies
            .iter()
            .any(|message| matches!(message, ServerMessage::Pong { id: 56 }))
    );
    assert!(matches!(
        &replies[response_index(&replies, 52).expect("health response")],
        ServerMessage::Response {
            id: 52,
            error: None,
            ..
        }
    ));
    let status_index = response_index(&replies, 50).expect("git status response");
    match &replies[status_index] {
        ServerMessage::Response {
            result: Some(value),
            error: None,
            ..
        } => {
            let status: cob_server_protocol::GitStatusResult =
                serde_json::from_value(value.clone()).unwrap();
            assert!(status.is_repo);
            assert!(
                status
                    .files
                    .iter()
                    .any(|file| file.path == "tracked.txt" && file.worktree == 'M')
            );
            assert!(
                status
                    .files
                    .iter()
                    .any(|file| file.path == "untracked.txt" && file.kind == "untracked")
            );
        }
        other => panic!("expected git status response, got {other:?}"),
    }
    let log_index = response_index(&replies, 51).expect("git log response");
    match &replies[log_index] {
        ServerMessage::Response {
            result: Some(value),
            error: None,
            ..
        } => {
            let log: cob_server_protocol::GitLogResult =
                serde_json::from_value(value.clone()).unwrap();
            assert_eq!(log.commits.len(), 1);
            assert_eq!(log.commits[0].subject, "initial");
        }
        other => panic!("expected git log response, got {other:?}"),
    }
    assert_eq!(
        replies
            .iter()
            .filter(|message| matches!(message, ServerMessage::Response { .. }))
            .count(),
        3
    );
    assert_registry_empty(&registry);
}

#[test]
fn cancel_registry_flips_an_active_token_once() {
    let registry = CancelRegistry::new();
    let token = registry.register(5);
    registry.cancel(5);
    assert!(token.signal().lock().unwrap().0);
    // A second cancel for the same id is a no-op while it stays active.
    registry.cancel(5);
    registry.finish(5);
    registry.assert_empty();
}

#[test]
fn malformed_frame_reports_error_and_keeps_connection() {
    let mut input = Vec::new();
    write_message(&mut input, &hello()).unwrap();
    input.extend_from_slice(b"not-json\n");
    write_message(
        &mut input,
        &ClientMessage::Request {
            id: 1,
            method: "health".into(),
            params: json!({}),
        },
    )
    .unwrap();
    let mut output = Vec::new();
    run_blocking(&mut Cursor::new(input), &mut output, config()).unwrap();
    let replies = messages(&output);
    assert!(
        matches!(&replies[1], ServerMessage::Error { error } if error.code == ErrorCode::MalformedFrame)
    );
    assert!(matches!(&replies[2], ServerMessage::Response { id: 1, .. }));
}


fn session_config() -> ServerConfig {
    ServerConfig::new().with_heartbeat_interval(Duration::from_secs(60))
}

/// Closes every session owned by `core` when the test ends, even on panic.
struct SessionCleanup {
    core: Arc<Core>,
}

impl SessionCleanup {
    fn new(core: &Arc<Core>) -> Self {
        Self {
            core: Arc::clone(core),
        }
    }
}

impl Drop for SessionCleanup {
    fn drop(&mut self) {
        for handle in self.core.sessions().list() {
            let _ = self.core.sessions().close(handle.id());
        }
    }
}

fn request_ok(
    connection: &mut Connection,
    id: u64,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    match connection.handle_request(id, method, &params) {
        Some(ServerMessage::Response {
            id: response_id,
            result: Some(result),
            error: None,
        }) => {
            assert_eq!(response_id, id);
            result
        }
        other => panic!("expected ok response for {method}, got {other:?}"),
    }
}

fn request_err(
    connection: &mut Connection,
    id: u64,
    method: &str,
    params: serde_json::Value,
) -> ProtocolError {
    match connection.handle_request(id, method, &params) {
        Some(ServerMessage::Response {
            id: response_id,
            result: None,
            error: Some(error),
        }) => {
            assert_eq!(response_id, id);
            error
        }
        other => panic!("expected error response for {method}, got {other:?}"),
    }
}

fn frame_text(frame: &TerminalFrame) -> String {
    frame.cells.iter().map(|cell| cell.ch).collect()
}

fn drain_events(connection: &mut Connection, out: &mut Vec<u8>) -> Vec<ServerMessage> {
    let before = out.len();
    connection.poll_events(out).unwrap();
    messages(&out[before..])
}

fn wait_for_event(
    connection: &mut Connection,
    timeout: Duration,
    mut matches: impl FnMut(&ServerMessage) -> bool,
) -> ServerMessage {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    loop {
        for message in drain_events(connection, &mut out) {
            if matches(&message) {
                return message;
            }
        }
        assert!(Instant::now() < deadline, "timed out waiting for event");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn default_config_advertises_session_capabilities() {
    let capabilities = ServerConfig::new().capabilities;
    assert!(capabilities.contains(&CAPABILITY_SESSION.to_string()));
    assert!(capabilities.contains(&CAPABILITY_TERMINAL.to_string()));
}

#[test]
fn ssh_and_stdio_reject_local_control_context_before_spawn() {
    let mut connection = Connection::new(ServerConfig::new());
    let error = request_err(
        &mut connection,
        1,
        METHOD_SESSION_CREATE,
        serde_json::json!({
            "cols": 80, "rows": 24,
            "control": {"endpoint":"127.0.0.1:12345","token":"pane-secret","pane_id":"p","exe":std::env::current_exe().unwrap()}
        }),
    );
    assert_eq!(error.code, ErrorCode::InvalidParams);
    assert!(connection.core.sessions().is_empty());
    assert!(!error.message.contains("pane-secret"));
}

#[test]
fn shared_tree_conflicts_detach_reap_and_restore() {
    use cob_server_protocol::*;
    use serde_json::json;
    let state = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let store = || {
        Core::new()
            .with_session_store(state.path().to_owned())
            .unwrap()
    };
    let core = Arc::new(store());
    let _cleanup = SessionCleanup::new(&core);
    let mut a = Connection::with_core(session_config(), core.clone());
    let mut b = Connection::with_core(session_config(), core.clone());
    let attach = json!({"session_id":"default"});
    assert_eq!(
        request_err(
            &mut b,
            1,
            METHOD_TREE_ATTACH,
            json!({"session_id":"unknown"})
        )
        .code,
        ErrorCode::NotFound
    );
    let first = request_ok(&mut b, 2, METHOD_TREE_ATTACH, attach.clone());
    assert_eq!(first["idle_days"], 7);
    let open = json!({"root":root.path()});
    let id = request_ok(&mut a, 1, METHOD_WORKSPACE_OPEN, open.clone())["id"].clone();
    let created = request_ok(
        &mut a,
        2,
        METHOD_SESSION_CREATE,
        json!({"cols":80,"rows":24}),
    );
    let terminal = created["session"]["session_id"].as_str().unwrap();
    let layout = json!({
        "layout":{"tabs":[{"id":"tab","title":"split","active_pane":"e",
            "root":{"type":"split","split_id":"s","direction":"row","ratio":0.4,
                "first":{"type":"leaf","pane_id":"t"},"second":{"type":"leaf","pane_id":"e"}}},
            {"id":"diff","title":"diff","root":{"type":"leaf","pane_id":"d"}}],"active_tab":"tab"},
        "panes":{"t":PaneRecord::terminal("shell","/").with_server_session(terminal,"term"),
            "e":PaneRecord::editor("editor","a.txt"),"d":PaneRecord::commit("diff","HEAD")}
    });
    let update = json!({"workspace_id":id,"expected_revision":0,"layout":layout});
    let mut invalid = update.clone();
    invalid["layout"]["panes"]
        .as_object_mut()
        .unwrap()
        .remove("t");
    assert_eq!(
        request_err(&mut a, 3, METHOD_TREE_UPDATE, invalid).code,
        ErrorCode::InvalidParams
    );
    assert_eq!(request_ok(&mut a, 4, METHOD_TREE_UPDATE, update.clone()), 1);
    assert_eq!(
        request_err(&mut b, 3, METHOD_TREE_UPDATE, update).code,
        ErrorCode::Conflict
    );
    let events = drain_events(&mut b, &mut vec![]);
    let [ServerMessage::Event { topic, payload, .. }] = events.as_slice() else {
        panic!("{events:?}")
    };
    assert_eq!(topic, TOPIC_TREE_CHANGED);
    assert_eq!(
        payload["workspaces"][0]["layout"]["panes"]["t"]["server_session"]["session_id"],
        terminal
    );
    assert!(!core.reap_sessions(u64::MAX, 604800));
    assert_eq!(core.sessions().len(), 1);
    assert_eq!(
        request_ok(&mut a, 5, METHOD_TREE_RETENTION, json!({"idle_days":2})),
        true
    );
    assert_eq!(
        request_ok(&mut a, 6, METHOD_TREE_DETACH, json!({"workspace_id":id})),
        true
    );
    let detached = request_ok(&mut b, 4, METHOD_TREE_ATTACH, attach.clone());
    let row = &detached["workspaces"][0];
    assert_eq!(row["attached"], false);
    assert!(row.get("layout").is_none());
    let time = row["last_active_at"].as_u64().unwrap();
    assert!(!core.reap_sessions(time + 172799, 604800));
    assert_eq!(core.sessions().len(), 1);
    assert!(!core.reap_sessions(time + 172800, 604800));
    assert!(core.sessions().is_empty());
    assert!(core.list_workspaces().is_empty());
    drop(a);
    drop(b);
    assert!(core.reap_sessions(u64::MAX, 604800));
    let restored = store();
    assert_eq!(
        restored.call(METHOD_WORKSPACE_OPEN, &open).unwrap()["id"],
        id
    );
    let view = restored.call(METHOD_TREE_ATTACH, &attach).unwrap();
    assert_eq!(view["idle_days"], 2);
    let layout = &view["workspaces"][0]["layout"];
    assert_eq!(layout["layout"]["tabs"][0]["active_pane"], "e");
    assert_eq!(layout["panes"]["d"]["commit"], "HEAD");
    assert!(layout["panes"]["t"].get("server_session").is_none());
}

#[test]
fn session_rpcs_create_attach_input_delta_snapshot_ack_detach_close() {
    let core = Arc::new(Core::new());
    let _cleanup = SessionCleanup::new(&core);
    let mut connection = Connection::with_core(session_config(), Arc::clone(&core));

    let create_params = SessionCreateParams {
        cwd: None,
        label: Some("rpc-session".into()),
        cols: 80,
        rows: 24,
        scrollback: None,
    };
    let created: SessionCreateResult = serde_json::from_value(request_ok(
        &mut connection,
        1,
        METHOD_SESSION_CREATE,
        serde_json::to_value(&create_params).unwrap(),
    ))
    .unwrap();
    let session_id = created.session.session_id.clone();
    assert_eq!(created.session.label, "rpc-session");
    assert_eq!(created.session.cols, 80);
    assert_eq!(created.session.rows, 24);
    assert!(created.session.running);
    assert!(created.session.exit_code.is_none());

    let listed: SessionListResult = serde_json::from_value(request_ok(
        &mut connection,
        2,
        METHOD_SESSION_LIST,
        json!({}),
    ))
    .unwrap();
    assert!(
        listed
            .sessions
            .iter()
            .any(|session| session.session_id == session_id)
    );

    let first: TerminalSnapshotResult = serde_json::from_value(request_ok(
        &mut connection,
        3,
        METHOD_TERMINAL_SNAPSHOT,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert_eq!(first.generation, 1);
    assert_eq!(first.snapshot.cols, 80);
    assert_eq!(first.snapshot.rows, 24);
    assert_eq!(first.snapshot.cells.len(), 80 * 24);

    let attached: SessionAttachResult = serde_json::from_value(request_ok(
        &mut connection,
        4,
        METHOD_SESSION_ATTACH,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert_eq!(attached.mode, SessionAttachMode::Snapshot);
    assert!(attached.snapshot.is_some());
    assert_eq!(attached.generation, 1);
    let attach_seq = attached.seq;

    let input_params = SessionInputParams {
        session_id: session_id.clone(),
        input: SessionInput::bytes(b"echo cobdeck_rpc_marker\r"),
    };
    let ok: OperationResult = serde_json::from_value(request_ok(
        &mut connection,
        5,
        METHOD_SESSION_INPUT,
        serde_json::to_value(&input_params).unwrap(),
    ))
    .unwrap();
    assert!(ok.ok);

    let mut out = Vec::new();
    let mut deltas: Vec<TerminalDeltaEnvelope> = Vec::new();
    let mut marker_seen = false;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut snapshot_id = 6;
    while Instant::now() < deadline && (!marker_seen || deltas.is_empty()) {
        for message in drain_events(&mut connection, &mut out) {
            if let ServerMessage::Event { topic, payload, .. } = message
                && topic == TOPIC_TERMINAL_DELTA
            {
                let envelope: TerminalDeltaEnvelope = serde_json::from_value(payload).unwrap();
                assert_eq!(envelope.session_id, session_id);
                assert_eq!(envelope.generation, 1);
                assert!(envelope.seq > attach_seq);
                if let Some(last) = deltas.last() {
                    assert!(envelope.seq > last.seq);
                }
                deltas.push(envelope);
            }
        }
        if !marker_seen {
            let snapshot: TerminalSnapshotResult = serde_json::from_value(request_ok(
                &mut connection,
                snapshot_id,
                METHOD_TERMINAL_SNAPSHOT,
                json!({ "session_id": session_id }),
            ))
            .unwrap();
            snapshot_id += 1;
            marker_seen = frame_text(&snapshot.snapshot).contains("cobdeck_rpc_marker");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(marker_seen, "shell did not echo the input marker");
    assert!(!deltas.is_empty(), "expected terminal.delta pushes");

    let acked = deltas.last().unwrap().seq;
    let ok: OperationResult = serde_json::from_value(request_ok(
        &mut connection,
        40,
        METHOD_SESSION_ACK,
        json!({ "session_id": session_id, "seq": acked }),
    ))
    .unwrap();
    assert!(ok.ok);
    let error = request_err(
        &mut connection,
        41,
        METHOD_SESSION_ACK,
        json!({ "session_id": session_id, "seq": acked + 1_000_000 }),
    );
    assert_eq!(error.code, ErrorCode::InvalidParams);

    let resumed: SessionAttachResult = serde_json::from_value(request_ok(
        &mut connection,
        42,
        METHOD_SESSION_ATTACH,
        json!({
            "session_id": session_id,
            "generation": 1,
            "last_acked_seq": acked,
        }),
    ))
    .unwrap();
    assert_eq!(resumed.mode, SessionAttachMode::Resume);
    assert!(resumed.snapshot.is_none());
    assert_eq!(resumed.generation, 1);
    let mut expected_seq = acked + 1;
    for delta in &resumed.deltas {
        assert_eq!(delta.seq, expected_seq);
        expected_seq += 1;
    }
    assert_eq!(expected_seq, resumed.seq + 1);

    let error = request_err(
        &mut connection,
        43,
        METHOD_SESSION_INPUT,
        json!({
            "session_id": session_id,
            "input": { "kind": "bytes", "data": "%%%" },
        }),
    );
    assert_eq!(error.code, ErrorCode::InvalidParams);

    let palette = json!({
        "ansi": (0..16).map(|i| json!({"r": i, "g": i, "b": i})).collect::<Vec<_>>(),
        "foreground": {"r": 1, "g": 2, "b": 3},
        "background": {"r": 4, "g": 5, "b": 6},
        "cursor": {"r": 7, "g": 8, "b": 9},
        "bright_foreground": {"r": 10, "g": 11, "b": 12},
        "dim_foreground": {"r": 13, "g": 14, "b": 15},
        "dim_background": {"r": 16, "g": 17, "b": 18},
    });
    let ok: OperationResult = serde_json::from_value(request_ok(
        &mut connection,
        44,
        METHOD_SESSION_SET_PALETTE,
        json!({ "session_id": session_id, "palette": palette }),
    ))
    .unwrap();
    assert!(ok.ok);

    let ok: OperationResult = serde_json::from_value(request_ok(
        &mut connection,
        45,
        METHOD_SESSION_DETACH,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert!(ok.ok);

    // Detached connections stop receiving pushes.
    let after_detach = SessionInputParams {
        session_id: session_id.clone(),
        input: SessionInput::bytes(b"echo after_detach\r"),
    };
    let _: OperationResult = serde_json::from_value(request_ok(
        &mut connection,
        46,
        METHOD_SESSION_INPUT,
        serde_json::to_value(&after_detach).unwrap(),
    ))
    .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(drain_events(&mut connection, &mut out).is_empty());

    let ok: OperationResult = serde_json::from_value(request_ok(
        &mut connection,
        47,
        METHOD_SESSION_CLOSE,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert!(ok.ok);
    let listed: SessionListResult = serde_json::from_value(request_ok(
        &mut connection,
        48,
        METHOD_SESSION_LIST,
        json!({}),
    ))
    .unwrap();
    assert!(listed.sessions.is_empty());
    let error = request_err(
        &mut connection,
        49,
        METHOD_SESSION_CLOSE,
        json!({ "session_id": session_id }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
    let error = request_err(
        &mut connection,
        50,
        METHOD_TERMINAL_SNAPSHOT,
        json!({ "session_id": session_id }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
    let error = request_err(
        &mut connection,
        51,
        METHOD_SESSION_DETACH,
        json!({ "session_id": session_id }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
}

#[test]
fn session_resize_pushes_a_fresh_snapshot_generation() {
    let core = Arc::new(Core::new());
    let _cleanup = SessionCleanup::new(&core);
    let mut connection = Connection::with_core(session_config(), Arc::clone(&core));

    let created: SessionCreateResult = serde_json::from_value(request_ok(
        &mut connection,
        1,
        METHOD_SESSION_CREATE,
        json!({ "label": "resize", "cols": 80, "rows": 24 }),
    ))
    .unwrap();
    let session_id = created.session.session_id.clone();

    let attached: SessionAttachResult = serde_json::from_value(request_ok(
        &mut connection,
        2,
        METHOD_SESSION_ATTACH,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert_eq!(attached.mode, SessionAttachMode::Snapshot);
    assert_eq!(attached.generation, 1);

    let ok: OperationResult = serde_json::from_value(request_ok(
        &mut connection,
        3,
        METHOD_SESSION_RESIZE,
        json!({ "session_id": session_id, "cols": 100, "rows": 30 }),
    ))
    .unwrap();
    assert!(ok.ok);

    let mut out = Vec::new();
    let mut pushed: Option<TerminalSnapshotEnvelope> = None;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline && pushed.is_none() {
        for message in drain_events(&mut connection, &mut out) {
            if let ServerMessage::Event { topic, payload, .. } = message
                && topic == TOPIC_TERMINAL_SNAPSHOT
            {
                pushed = Some(serde_json::from_value(payload).unwrap());
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let pushed = pushed.expect("resize pushed no snapshot");
    assert_eq!(pushed.session_id, session_id);
    assert_eq!(pushed.generation, 2);
    assert!(pushed.seq > attached.seq);
    assert_eq!(pushed.snapshot.cols, 100);
    assert_eq!(pushed.snapshot.rows, 30);
    assert_eq!(pushed.snapshot.cells.len(), 100 * 30);

    let after: TerminalSnapshotResult = serde_json::from_value(request_ok(
        &mut connection,
        4,
        METHOD_TERMINAL_SNAPSHOT,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert_eq!(after.generation, 2);
    assert!(after.seq >= pushed.seq);
    assert_eq!(after.snapshot.cols, 100);
    assert_eq!(after.snapshot.rows, 30);

    let stale: SessionAttachResult = serde_json::from_value(request_ok(
        &mut connection,
        5,
        METHOD_SESSION_ATTACH,
        json!({
            "session_id": session_id,
            "generation": 1,
            "last_acked_seq": attached.seq,
        }),
    ))
    .unwrap();
    assert_eq!(stale.mode, SessionAttachMode::Snapshot);
    assert_eq!(stale.generation, 2);
    assert!(stale.snapshot.is_some());

    let resumed: SessionAttachResult = serde_json::from_value(request_ok(
        &mut connection,
        6,
        METHOD_SESSION_ATTACH,
        json!({
            "session_id": session_id,
            "generation": pushed.generation,
            "last_acked_seq": pushed.seq,
        }),
    ))
    .unwrap();
    assert_eq!(resumed.mode, SessionAttachMode::Resume);
    assert!(resumed.snapshot.is_none());
    assert_eq!(resumed.generation, 2);
    let mut expected_seq = pushed.seq + 1;
    for delta in &resumed.deltas {
        assert_eq!(delta.seq, expected_seq);
        expected_seq += 1;
    }
    assert_eq!(expected_seq, resumed.seq + 1);
}

#[test]
fn session_events_reach_other_attached_connections() {
    let core = Arc::new(Core::new());
    let _cleanup = SessionCleanup::new(&core);
    let mut creator = Connection::with_core(session_config(), Arc::clone(&core));
    let mut viewer = Connection::with_core(session_config(), Arc::clone(&core));

    let created: SessionCreateResult = serde_json::from_value(request_ok(
        &mut creator,
        1,
        METHOD_SESSION_CREATE,
        json!({ "label": "events", "cols": 80, "rows": 24 }),
    ))
    .unwrap();
    let session_id = created.session.session_id.clone();

    let attached: SessionAttachResult = serde_json::from_value(request_ok(
        &mut viewer,
        1,
        METHOD_SESSION_ATTACH,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert_eq!(attached.mode, SessionAttachMode::Snapshot);

    let ok: OperationResult = serde_json::from_value(request_ok(
        &mut creator,
        2,
        METHOD_SESSION_CLOSE,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert!(ok.ok);

    let event = wait_for_event(&mut viewer, Duration::from_secs(10), |message| {
        // Startup metadata can reach the viewer before the close event.
        let ServerMessage::Event { topic, payload, .. } = message else {
            return false;
        };
        topic == TOPIC_SESSION_EVENT
            && matches!(
                serde_json::from_value::<SessionEventEnvelope>(payload.clone())
                    .unwrap()
                    .event,
                SessionEventDto::Exited { .. }
            )
    });
    match event {
        ServerMessage::Event { payload, .. } => {
            let envelope: SessionEventEnvelope = serde_json::from_value(payload).unwrap();
            assert_eq!(envelope.session_id, session_id);
            assert!(matches!(
                envelope.event,
                SessionEventDto::Exited { code: None }
            ));
        }
        other => panic!("expected session.event push, got {other:?}"),
    }
}

#[test]
fn session_outlives_its_connection_and_can_be_attached_again() {
    let core = Arc::new(Core::new());
    let _cleanup = SessionCleanup::new(&core);
    let session_id = {
        let mut first = Connection::with_core(session_config(), Arc::clone(&core));
        let created: SessionCreateResult = serde_json::from_value(request_ok(
            &mut first,
            1,
            METHOD_SESSION_CREATE,
            json!({ "label": "persist", "cols": 80, "rows": 24 }),
        ))
        .unwrap();
        let session_id = created.session.session_id;
        let attached: SessionAttachResult = serde_json::from_value(request_ok(
            &mut first,
            2,
            METHOD_SESSION_ATTACH,
            json!({ "session_id": session_id }),
        ))
        .unwrap();
        assert_eq!(attached.mode, SessionAttachMode::Snapshot);
        session_id
    };

    let mut second = Connection::with_core(session_config(), Arc::clone(&core));
    let listed: SessionListResult =
        serde_json::from_value(request_ok(&mut second, 1, METHOD_SESSION_LIST, json!({})))
            .unwrap();
    let listed_session = listed
        .sessions
        .iter()
        .find(|session| session.session_id == session_id)
        .expect("session survives its first connection");
    assert!(!listed_session.attached);
    assert!(listed_session.detached_since.is_some());
    let snapshot: TerminalSnapshotResult = serde_json::from_value(request_ok(
        &mut second,
        2,
        METHOD_TERMINAL_SNAPSHOT,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert_eq!(snapshot.snapshot.cols, 80);
    let attached: SessionAttachResult = serde_json::from_value(request_ok(
        &mut second,
        3,
        METHOD_SESSION_ATTACH,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert_eq!(attached.mode, SessionAttachMode::Snapshot);
    assert!(attached.snapshot.is_some());
    let listed: SessionListResult =
        serde_json::from_value(request_ok(&mut second, 4, METHOD_SESSION_LIST, json!({})))
            .unwrap();
    assert!(
        listed
            .sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .is_some_and(|session| session.attached && session.detached_since.is_none())
    );
    let ok: OperationResult = serde_json::from_value(request_ok(
        &mut second,
        5,
        METHOD_SESSION_CLOSE,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert!(ok.ok);
}

#[test]
fn session_push_gap_resyncs_with_a_snapshot() {
    let core = Arc::new(Core::new());
    let _cleanup = SessionCleanup::new(&core);
    let mut connection = Connection::with_core(session_config(), Arc::clone(&core));
    let created: SessionCreateResult = serde_json::from_value(request_ok(
        &mut connection,
        1,
        METHOD_SESSION_CREATE,
        json!({ "label": "resync", "cols": 80, "rows": 24 }),
    ))
    .unwrap();
    let session_id = created.session.session_id.clone();
    let attached: SessionAttachResult = serde_json::from_value(request_ok(
        &mut connection,
        2,
        METHOD_SESSION_ATTACH,
        json!({ "session_id": session_id }),
    ))
    .unwrap();

    // Advance the authoritative state without polling the connection so
    // its attached cursor stays at `attached.seq`.
    let numeric_id = session_id.parse::<u64>().unwrap();
    core.sessions()
        .input(numeric_id, &SessionInput::bytes(b"echo resync_marker\r"))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if core
            .sessions()
            .try_snapshot(numeric_id)
            .is_some_and(|snapshot| snapshot.seq > attached.seq)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        core.sessions()
            .try_snapshot(numeric_id)
            .is_some_and(|snapshot| snapshot.seq > attached.seq),
        "authoritative state never advanced"
    );

    let gap_seq = attached.seq + 5;
    let push = SessionPush {
        session_id: session_id.clone(),
        seq: gap_seq,
        kind: SessionPushKind::Delta(TerminalDeltaEnvelope {
            session_id: session_id.clone(),
            generation: attached.generation,
            seq: gap_seq,
            delta: TerminalFrameDelta {
                from_generation: 0,
                to_generation: 0,
                cells: Vec::new(),
                wrapped_rows: None,
                cursor: None,
                display_offset: None,
                history_size: None,
                modes: None,
                hyperlinks: None,
                row_timestamps: None,
            },
        }),
    };
    let mut out = Vec::new();
    connection.apply_session_push(push, &mut out).unwrap();
    let replies = messages(&out);
    assert_eq!(replies.len(), 1);
    match &replies[0] {
        ServerMessage::Event { topic, payload, .. } => {
            assert_eq!(topic, TOPIC_TERMINAL_SNAPSHOT);
            let envelope: TerminalSnapshotEnvelope =
                serde_json::from_value(payload.clone()).unwrap();
            assert_eq!(envelope.session_id, session_id);
            assert_eq!(envelope.generation, attached.generation);
            assert_eq!(envelope.snapshot.cols, 80);
        }
        other => panic!("expected snapshot push, got {other:?}"),
    }
}

#[test]
fn session_rpcs_report_invalid_params_and_not_found() {
    let mut connection = Connection::new(session_config());
    let error = request_err(
        &mut connection,
        1,
        METHOD_SESSION_CREATE,
        json!({ "cols": 80 }),
    );
    assert_eq!(error.code, ErrorCode::InvalidParams);
    let error = request_err(
        &mut connection,
        2,
        METHOD_SESSION_CREATE,
        json!({ "cols": 0, "rows": 24 }),
    );
    assert_eq!(error.code, ErrorCode::InvalidParams);
    let error = request_err(
        &mut connection,
        3,
        METHOD_SESSION_ATTACH,
        json!({ "session_id": "missing" }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
    let error = request_err(
        &mut connection,
        4,
        METHOD_TERMINAL_SNAPSHOT,
        json!({ "session_id": "999999" }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
    let error = request_err(
        &mut connection,
        5,
        METHOD_SESSION_INPUT,
        json!({
            "session_id": "999999",
            "input": { "kind": "bytes", "data": "aGk=" },
        }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
    let error = request_err(
        &mut connection,
        6,
        METHOD_SESSION_ACK,
        json!({ "session_id": "999999", "seq": 1 }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
    let error = request_err(
        &mut connection,
        7,
        METHOD_SESSION_RESIZE,
        json!({ "session_id": "999999", "cols": 0, "rows": 24 }),
    );
    assert_eq!(error.code, ErrorCode::InvalidParams);
    let error = request_err(
        &mut connection,
        8,
        METHOD_SESSION_RESIZE,
        json!({ "session_id": "999999", "cols": 80, "rows": 24 }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
    let error = request_err(
        &mut connection,
        9,
        METHOD_SESSION_SET_PALETTE,
        json!({ "session_id": "999999" }),
    );
    assert_eq!(error.code, ErrorCode::InvalidParams);
    let error = request_err(
        &mut connection,
        10,
        METHOD_SESSION_DETACH,
        json!({ "session_id": "999999" }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
}

#[test]
fn default_config_advertises_agent_capability() {
    let capabilities = ServerConfig::new().capabilities;
    assert!(capabilities.contains(&CAPABILITY_AGENT.to_string()));
    assert!(capabilities.contains(&CAPABILITY_SESSION.to_string()));
    assert!(capabilities.contains(&CAPABILITY_TERMINAL.to_string()));
}

#[test]
fn handshake_welcome_advertises_agent_capability() {
    let mut wire = Vec::new();
    write_message(&mut wire, &hello()).unwrap();
    write_message(&mut wire, &ClientMessage::Goodbye).unwrap();
    let mut output = Vec::new();
    run_blocking(&mut Cursor::new(wire), &mut output, ServerConfig::new()).unwrap();
    let replies = messages(&output);
    match &replies[0] {
        ServerMessage::Welcome { capabilities, .. } => {
            assert!(capabilities.contains(&CAPABILITY_AGENT.to_string()));
        }
        other => panic!("expected welcome, got {other:?}"),
    }
}

#[test]
fn agent_rpcs_list_snapshot_and_terminal_projection() {
    let core = Arc::new(Core::new());
    let _cleanup = SessionCleanup::new(&core);
    let mut connection = Connection::with_core(session_config(), Arc::clone(&core));
    let created: SessionCreateResult = serde_json::from_value(request_ok(
        &mut connection,
        1,
        METHOD_SESSION_CREATE,
        json!({ "label": "agent-rpc", "cols": 80, "rows": 24 }),
    ))
    .unwrap();
    let session_id = created.session.session_id.clone();

    let listed: AgentListResult =
        serde_json::from_value(request_ok(&mut connection, 2, METHOD_AGENT_LIST, json!({})))
            .unwrap();
    let entry = listed
        .agents
        .iter()
        .find(|snapshot| snapshot.session_id == session_id)
        .expect("agent list entry");
    assert_eq!(entry.agent, None, "shell keeps the terminal projection");
    assert!(entry.seq >= 1);
    assert!(entry.running);
    assert!(entry.pending.is_empty());

    let snapshot: AgentSnapshot = serde_json::from_value(request_ok(
        &mut connection,
        3,
        METHOD_AGENT_SNAPSHOT,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert_eq!(snapshot.session_id, session_id);
    assert_eq!(snapshot.agent, None);
    assert!(snapshot.seq >= entry.seq);

    let error = request_err(
        &mut connection,
        4,
        METHOD_AGENT_SNAPSHOT,
        json!({ "session_id": "missing" }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
    let error = request_err(
        &mut connection,
        5,
        METHOD_AGENT_SNAPSHOT,
        json!({ "session_id": "999999" }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
    let error = request_err(&mut connection, 6, METHOD_AGENT_SNAPSHOT, json!({}));
    assert_eq!(error.code, ErrorCode::InvalidParams);
}

#[test]
fn agent_respond_resolves_pending_and_pushes_agent_changed() {
    let core = Arc::new(Core::new());
    let _cleanup = SessionCleanup::new(&core);
    let mut connection = Connection::with_core(session_config(), Arc::clone(&core));
    let created: SessionCreateResult = serde_json::from_value(request_ok(
        &mut connection,
        1,
        METHOD_SESSION_CREATE,
        json!({ "label": "agent-push", "cols": 80, "rows": 24 }),
    ))
    .unwrap();
    let session_id = created.session.session_id.clone();
    let numeric_id: u64 = session_id.parse().unwrap();

    let initial: AgentSnapshot = serde_json::from_value(request_ok(
        &mut connection,
        2,
        METHOD_AGENT_SNAPSHOT,
        json!({ "session_id": session_id }),
    ))
    .unwrap();

    // Unknown session id reports not_found and writes nothing.
    let error = request_err(
        &mut connection,
        3,
        METHOD_AGENT_RESPOND,
        json!({
            "session_id": "999999",
            "interaction_id": "p-1",
            "input": { "kind": "text", "text": "allow" }
        }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);

    let reported = core
        .agents()
        .report_pending(numeric_id, "p-1", "permission", "Allow edit?")
        .expect("report pending");
    assert_eq!(reported.pending.len(), 1);
    assert!(reported.seq > initial.seq);

    // Unknown interaction id reports not_found and leaves the queue intact.
    let error = request_err(
        &mut connection,
        4,
        METHOD_AGENT_RESPOND,
        json!({
            "session_id": session_id,
            "interaction_id": "missing",
            "input": { "kind": "text", "text": "allow" }
        }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);

    let mut out = Vec::new();
    let pushed = drain_events(&mut connection, &mut out);
    let event = pushed
        .iter()
        .find_map(|message| match message {
            ServerMessage::Event {
                topic,
                seq,
                payload,
            } if topic == TOPIC_AGENT_CHANGED => Some((*seq, payload.clone())),
            _ => None,
        })
        .expect("agent.changed push");
    assert_eq!(event.0, reported.seq);
    let envelope: AgentChangedEnvelope = serde_json::from_value(event.1).unwrap();
    assert_eq!(envelope.session_id, session_id);
    assert_eq!(envelope.seq, reported.seq);
    assert_eq!(envelope.snapshot, reported);

    let still_pending: AgentSnapshot = serde_json::from_value(request_ok(
        &mut connection,
        5,
        METHOD_AGENT_SNAPSHOT,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert_eq!(
        still_pending
            .pending
            .iter()
            .map(|pending| pending.id.as_str())
            .collect::<Vec<_>>(),
        vec!["p-1"]
    );

    // Respond resolves the entry once, writes the reply and returns the
    // resulting snapshot.
    let responded: AgentRespondResult = serde_json::from_value(request_ok(
        &mut connection,
        6,
        METHOD_AGENT_RESPOND,
        json!({
            "session_id": session_id,
            "interaction_id": "p-1",
            "input": { "kind": "text", "text": "" }
        }),
    ))
    .unwrap();
    assert!(responded.snapshot.pending.is_empty());
    assert!(responded.snapshot.seq > still_pending.seq);

    let mut out = Vec::new();
    let mut matched = None;
    for message in drain_events(&mut connection, &mut out) {
        if let ServerMessage::Event {
            topic,
            seq,
            payload,
        } = message
        {
            if topic == TOPIC_AGENT_CHANGED {
                let envelope: AgentChangedEnvelope = serde_json::from_value(payload).unwrap();
                assert_eq!(envelope.session_id, session_id);
                assert_eq!(envelope.seq, seq);
                if envelope.seq == responded.snapshot.seq {
                    matched = Some(envelope);
                }
            }
        }
    }
    assert_eq!(matched.expect("respond push").snapshot, responded.snapshot);

    // A repeated respond is not_found.
    let error = request_err(
        &mut connection,
        7,
        METHOD_AGENT_RESPOND,
        json!({
            "session_id": session_id,
            "interaction_id": "p-1",
            "input": { "kind": "text", "text": "" }
        }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
}

#[test]
fn agent_seen_acknowledges_session_and_reports_errors() {
    let core = Arc::new(Core::new());
    let _cleanup = SessionCleanup::new(&core);
    let mut connection = Connection::with_core(session_config(), Arc::clone(&core));
    let created: SessionCreateResult = serde_json::from_value(request_ok(
        &mut connection,
        1,
        METHOD_SESSION_CREATE,
        json!({ "label": "agent-seen", "cols": 80, "rows": 24 }),
    ))
    .unwrap();
    let session_id = created.session.session_id.clone();

    let initial: AgentSnapshot = serde_json::from_value(request_ok(
        &mut connection,
        2,
        METHOD_AGENT_SNAPSHOT,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert!(!initial.finished_unread);

    // A valid acknowledgement returns the generic operation result, not a
    // snapshot.
    let acknowledged = request_ok(
        &mut connection,
        3,
        METHOD_AGENT_SEEN,
        json!({ "session_id": session_id }),
    );
    assert_eq!(acknowledged, json!({ "ok": true }));
    assert!(acknowledged.get("snapshot").is_none());

    let after: AgentSnapshot = serde_json::from_value(request_ok(
        &mut connection,
        4,
        METHOD_AGENT_SNAPSHOT,
        json!({ "session_id": session_id }),
    ))
    .unwrap();
    assert!(!after.finished_unread);

    // Unknown sessions report not_found; malformed parameters report
    // invalid_params.
    let error = request_err(
        &mut connection,
        5,
        METHOD_AGENT_SEEN,
        json!({ "session_id": "999999" }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
    let error = request_err(
        &mut connection,
        6,
        METHOD_AGENT_SEEN,
        json!({ "session_id": "missing" }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
    let error = request_err(&mut connection, 7, METHOD_AGENT_SEEN, json!({}));
    assert_eq!(error.code, ErrorCode::InvalidParams);
}

#[test]
fn default_config_advertises_host_capability() {
    let capabilities = ServerConfig::new().capabilities;
    assert!(capabilities.contains(&CAPABILITY_HOST.to_string()));
    assert!(capabilities.contains(&CAPABILITY_AGENT.to_string()));
}

#[test]
fn handshake_welcome_advertises_host_capability() {
    let mut wire = Vec::new();
    write_message(&mut wire, &hello()).unwrap();
    write_message(&mut wire, &ClientMessage::Goodbye).unwrap();
    let mut output = Vec::new();
    run_blocking(&mut Cursor::new(wire), &mut output, ServerConfig::new()).unwrap();
    let replies = messages(&output);
    match &replies[0] {
        ServerMessage::Welcome { capabilities, .. } => {
            assert!(capabilities.contains(&CAPABILITY_HOST.to_string()));
        }
        other => panic!("expected welcome, got {other:?}"),
    }
}

#[test]
fn host_info_defaults_to_non_empty_server_home() {
    let mut connection = Connection::new(config());
    let info: HostInfoResult =
        serde_json::from_value(request_ok(&mut connection, 1, METHOD_HOST_INFO, json!({})))
            .unwrap();
    assert!(!info.home.is_empty());
    assert_eq!(info.home, server_host_home().display().to_string());
}

#[test]
fn host_rpcs_report_info_list_dirs_and_canonicalize() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::create_dir(root.join("Docs")).unwrap();
    std::fs::write(root.join("readme.txt"), b"x").unwrap();

    let core = Arc::new(Core::new().with_home_dir(root.clone()));
    let mut connection = Connection::with_core(config(), core);

    let info: HostInfoResult =
        serde_json::from_value(request_ok(&mut connection, 1, METHOD_HOST_INFO, json!({})))
            .unwrap();
    assert_eq!(info.home, root.display().to_string());

    let listing: HostListDirsResult = serde_json::from_value(request_ok(
        &mut connection,
        2,
        METHOD_HOST_LIST_DIRS,
        json!({ "path": root.display().to_string() }),
    ))
    .unwrap();
    assert_eq!(listing.path, root.display().to_string());
    let names: Vec<&str> = listing
        .dirs
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names, ["Docs", "src"]);
    assert_eq!(
        listing.dirs[0].path,
        root.join("Docs").display().to_string()
    );

    let canonical: HostDirResult = serde_json::from_value(request_ok(
        &mut connection,
        3,
        METHOD_HOST_CANONICAL_DIR,
        json!({ "path": root.join("src").display().to_string() }),
    ))
    .unwrap();
    assert_eq!(canonical.path, root.join("src").display().to_string());

    let error = request_err(
        &mut connection,
        4,
        METHOD_HOST_CANONICAL_DIR,
        json!({ "path": "relative" }),
    );
    assert_eq!(error.code, ErrorCode::InvalidParams);
    let error = request_err(
        &mut connection,
        5,
        METHOD_HOST_LIST_DIRS,
        json!({ "path": root.join("readme.txt").display().to_string() }),
    );
    assert_eq!(error.code, ErrorCode::NotADirectory);
    let error = request_err(
        &mut connection,
        6,
        METHOD_HOST_LIST_DIRS,
        json!({ "path": root.join("missing").display().to_string() }),
    );
    assert_eq!(error.code, ErrorCode::NotFound);
}

#[test]
fn chat_discovery_returns_launchers_without_version_probes() {
    let mut connection = Connection::with_core(session_config(), Arc::new(Core::new()));
    let mut out = Vec::new();
    connection.on_message(hello(), &mut out).unwrap();
    let immediate =
        connection.handle_request(2, METHOD_AGENT_DISCOVER, &json!({"for_chat": true}));
    assert!(immediate.is_none());
    wait_for_jobs(&mut connection, &mut out);

    let replies = messages(&out);
    let index = response_index(&replies, 2).expect("chat discovery response");
    let ServerMessage::Response {
        result: Some(value),
        error: None,
        ..
    } = &replies[index]
    else {
        panic!("chat discovery failed: {:?}", replies[index]);
    };
    let result: AgentDiscoveryResult = serde_json::from_value(value.clone()).unwrap();
    assert!(!result.agents.is_empty());
    for entry in result.agents {
        assert_eq!(entry.version, None, "{}", entry.id);
        assert_eq!(entry.installed, entry.path.is_some(), "{}", entry.id);
        assert_ne!(entry.health, AgentHealthDto::ProbeFailed, "{}", entry.id);
    }
}

#[test]
fn agent_discover_runs_on_a_background_worker() {
    let core = Arc::new(Core::new());
    let mut connection = Connection::with_core(session_config(), Arc::clone(&core));
    let mut out = Vec::new();
    connection.on_message(hello(), &mut out).unwrap();

    let immediate = connection.handle_request(2, METHOD_AGENT_DISCOVER, &json!({}));
    assert!(
        immediate.is_none(),
        "agent.discover must be deferred to a background worker"
    );
    wait_for_jobs(&mut connection, &mut out);

    let replies = messages(&out);
    let index = response_index(&replies, 2).expect("agent.discover response");
    match &replies[index] {
        ServerMessage::Response {
            id: 2,
            result: Some(value),
            error: None,
        } => {
            let result: AgentDiscoveryResult = serde_json::from_value(value.clone()).unwrap();
            assert!(
                !result.agents.is_empty(),
                "agent.discover must return the registry entries"
            );
            let mut seen = HashSet::new();
            for entry in &result.agents {
                assert!(seen.insert(entry.id.clone()), "duplicate id {}", entry.id);
                if entry.installed {
                    assert!(
                        entry.path.as_deref().is_some_and(|path| !path.is_empty()),
                        "installed agent {} must report a path",
                        entry.id
                    );
                    assert!(
                        matches!(
                            entry.health,
                            AgentHealthDto::Ok | AgentHealthDto::ProbeFailed
                        ),
                        "unexpected health for {}: {:?}",
                        entry.id,
                        entry.health
                    );
                } else {
                    assert_eq!(entry.path, None, "{}", entry.id);
                    assert_eq!(entry.version, None, "{}", entry.id);
                    assert_eq!(entry.health, AgentHealthDto::Missing, "{}", entry.id);
                }
            }
        }
        other => panic!("expected agent.discover result, got {other:?}"),
    }
}
