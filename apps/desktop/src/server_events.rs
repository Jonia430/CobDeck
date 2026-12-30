//! Pure decisions for server-pushed workspace events.
//!
//! `ServerFs::subscribe_events` delivers [`EventView`] frames. This module
//! validates their workspace, generation and sequence position and maps them
//! to refresh actions for the visible dock. Keeping the
//! mapping free of GPUI lets the shell own the subscription task while these
//! rules stay unit-testable.

use cob_server_client::EventView;
/// UI invalidations decoded from the wire. No native watcher lives here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WatchBatch {
    pub paths: Vec<String>,
    pub tree_paths: Vec<String>,
    pub overflow: bool,
    pub git_changed: bool,
}
use cob_server_protocol::{
    EventsLaggedPayload, EventsSinceResult, FilesChangedPayload, GitChangedPayload,
    TOPIC_EVENTS_LAGGED, TOPIC_FILES_CHANGED, TOPIC_GIT_CHANGED,
};
use serde_json::Value;

/// Topics the desktop subscribes to for a server workspace.
pub(crate) const SERVER_EVENT_TOPICS: [&str; 3] =
    [TOPIC_FILES_CHANGED, TOPIC_GIT_CHANGED, TOPIC_EVENTS_LAGGED];

/// Owned topic list for `ServerFs::subscribe_events`.
pub(crate) fn subscription_topics() -> Vec<String> {
    SERVER_EVENT_TOPICS
        .iter()
        .map(|topic| (*topic).to_string())
        .collect()
}

/// Identity of one subscription task. Every async result checks these values
/// before touching the active workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServerEventGuard {
    pub(crate) ui_workspace_id: String,
    pub(crate) host_generation: u64,
    pub(crate) task_generation: u64,
}

/// Whether a result from `guard` still belongs to the visible, active
/// workspace.
pub(crate) fn guard_is_current(
    tool_visible: bool,
    host_generation: u64,
    active_ws: &str,
    current_task_generation: u64,
    guard: &ServerEventGuard,
) -> bool {
    tool_visible
        && host_generation == guard.host_generation
        && active_ws == guard.ui_workspace_id
        && current_task_generation == guard.task_generation
}

/// Refresh work a server event asks the shell to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ServerEventAction {
    /// Keep content edits as well as tree changes so a live search updates.
    Files(WatchBatch),
    /// Refresh the GIT panel.
    Git,
    /// Rebuild the FILES tree and Git panel after a replay reset.
    ReloadAll,
}

fn files_refresh(payload: FilesChangedPayload) -> Option<ServerEventAction> {
    if payload.paths.is_empty()
        && payload.tree_paths.is_empty()
        && !payload.overflow
        && !payload.git_changed
    {
        return None;
    }
    Some(ServerEventAction::Files(WatchBatch {
        paths: payload.paths,
        tree_paths: payload.tree_paths,
        overflow: payload.overflow,
        git_changed: payload.git_changed,
    }))
}

/// Decision for one live pushed event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EventDecision {
    Apply(ServerEventAction),
    /// The push stream dropped events; replay from the last applied sequence.
    Backfill {
        after_seq: u64,
    },
    Ignore,
}

/// Decision for an `events.since` replay result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BackfillDecision {
    /// Replay the recorded actions in order; the cursor advanced to `next_seq`.
    Apply {
        actions: Vec<ServerEventAction>,
        next_seq: u64,
    },
    /// The server cannot replay the gap (or its generation is older than the
    /// subscription's): rebuild snapshots and advance the cursor.
    Reset { next_seq: u64 },
    /// The response belongs to another workspace; discard it.
    Ignore,
}

/// Client-side position in the server workspace event stream.
///
/// `last_seq` is the last event sequence whose effect was applied (or covered
/// by a full snapshot). It deliberately does not follow an `events.lagged`
/// notice: that notice's own sequence is the newest *omitted* event, so
/// `events.since` must start after the previously applied sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServerEventCursor {
    server_workspace_id: String,
    generation: u64,
    last_seq: u64,
}

impl ServerEventCursor {
    pub(crate) fn new(workspace_id: impl Into<String>, generation: u64, last_seq: u64) -> Self {
        Self {
            server_workspace_id: workspace_id.into(),
            generation,
            last_seq,
        }
    }

    /// Decide what to do for one pushed event and advance the cursor when the
    /// event is accepted.
    pub(crate) fn on_event(&mut self, event: &EventView) -> EventDecision {
        if event.seq <= self.last_seq {
            return EventDecision::Ignore;
        }
        match event.topic.as_str() {
            TOPIC_FILES_CHANGED => match self.files_action(event.seq, &event.payload) {
                Some(action) => EventDecision::Apply(action),
                None => EventDecision::Ignore,
            },
            TOPIC_GIT_CHANGED => {
                if self.apply_git(event.seq, &event.payload) {
                    EventDecision::Apply(ServerEventAction::Git)
                } else {
                    EventDecision::Ignore
                }
            }
            TOPIC_EVENTS_LAGGED => {
                let Ok(payload) =
                    serde_json::from_value::<EventsLaggedPayload>(event.payload.clone())
                else {
                    return EventDecision::Ignore;
                };
                if payload.workspace_id != self.server_workspace_id {
                    return EventDecision::Ignore;
                }
                EventDecision::Backfill {
                    after_seq: self.last_seq,
                }
            }
            _ => EventDecision::Ignore,
        }
    }

    /// Decide how to apply an `events.since` response and advance the cursor.
    pub(crate) fn on_backfill(&mut self, result: &EventsSinceResult) -> BackfillDecision {
        if result.workspace_id != self.server_workspace_id {
            return BackfillDecision::Ignore;
        }
        let next_seq = self.last_seq.max(result.seq);
        if result.reset || result.generation < self.generation {
            return self.reset_backfill(next_seq, result.generation);
        }
        let baseline_generation = self.generation;
        let mut generation = self.generation.max(result.generation);
        let mut actions = Vec::new();
        for record in &result.events {
            if record.seq <= self.last_seq {
                continue;
            }
            match record.topic.as_str() {
                TOPIC_FILES_CHANGED => {
                    let Ok(payload) =
                        serde_json::from_value::<FilesChangedPayload>(record.payload.clone())
                    else {
                        return self.reset_backfill(next_seq, result.generation);
                    };
                    if payload.workspace_id != self.server_workspace_id
                        || payload.generation < baseline_generation
                    {
                        return self.reset_backfill(next_seq, result.generation);
                    }
                    generation = generation.max(payload.generation);
                    actions.extend(files_refresh(payload));
                }
                TOPIC_GIT_CHANGED => {
                    let Ok(payload) =
                        serde_json::from_value::<GitChangedPayload>(record.payload.clone())
                    else {
                        return self.reset_backfill(next_seq, result.generation);
                    };
                    if payload.workspace_id != self.server_workspace_id
                        || payload.generation < baseline_generation
                    {
                        return self.reset_backfill(next_seq, result.generation);
                    }
                    generation = generation.max(payload.generation);
                    actions.push(ServerEventAction::Git);
                }
                // Lag notices are live-only and are never stored in the log.
                // Any other topic cannot be applied incrementally, so fall
                // back to a full snapshot reload.
                _ => return self.reset_backfill(next_seq, result.generation),
            }
        }
        self.last_seq = next_seq;
        self.generation = generation;
        BackfillDecision::Apply { actions, next_seq }
    }

    /// `events.since` failed after an `events.lagged` notice. The shell reloads
    /// snapshots, which covers every event through `dropped_seq`.
    pub(crate) fn on_backfill_error(&mut self, dropped_seq: u64) {
        self.last_seq = self.last_seq.max(dropped_seq);
    }

    fn files_action(&mut self, seq: u64, payload: &Value) -> Option<ServerEventAction> {
        let payload = serde_json::from_value::<FilesChangedPayload>(payload.clone()).ok()?;
        if payload.workspace_id != self.server_workspace_id || payload.generation < self.generation
        {
            return None;
        }
        self.last_seq = seq;
        self.generation = self.generation.max(payload.generation);
        files_refresh(payload)
    }

    fn apply_git(&mut self, seq: u64, payload: &Value) -> bool {
        let Ok(payload) = serde_json::from_value::<GitChangedPayload>(payload.clone()) else {
            return false;
        };
        if payload.workspace_id != self.server_workspace_id || payload.generation < self.generation
        {
            return false;
        }
        self.last_seq = seq;
        self.generation = self.generation.max(payload.generation);
        true
    }

    fn reset_backfill(&mut self, next_seq: u64, result_generation: u64) -> BackfillDecision {
        self.last_seq = next_seq;
        self.generation = self.generation.max(result_generation);
        BackfillDecision::Reset { next_seq }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cob_server_protocol::{
        EventRecord, EventsLaggedPayload, EventsSinceResult, FilesChangedPayload, GitChangedPayload,
    };
    use serde_json::json;

    const WORKSPACE: &str = "ws-7";

    fn cursor() -> ServerEventCursor {
        ServerEventCursor::new(WORKSPACE, 11, 40)
    }

    fn files_event(
        seq: u64,
        generation: u64,
        workspace: &str,
        tree_paths: &[&str],
        overflow: bool,
        git_changed: bool,
    ) -> EventView {
        let payload = serde_json::to_value(FilesChangedPayload {
            workspace_id: workspace.into(),
            generation,
            paths: tree_paths.iter().map(|path| (*path).to_string()).collect(),
            tree_paths: tree_paths.iter().map(|path| (*path).to_string()).collect(),
            overflow,
            git_changed,
        })
        .unwrap();
        EventView {
            topic: TOPIC_FILES_CHANGED.into(),
            seq,
            payload,
        }
    }

    fn git_event(seq: u64, generation: u64, workspace: &str) -> EventView {
        let payload = serde_json::to_value(GitChangedPayload {
            workspace_id: workspace.into(),
            generation,
        })
        .unwrap();
        EventView {
            topic: TOPIC_GIT_CHANGED.into(),
            seq,
            payload,
        }
    }

    fn lagged_event(seq: u64, workspace: &str) -> EventView {
        let payload = serde_json::to_value(EventsLaggedPayload {
            workspace_id: workspace.into(),
            dropped: 4,
            seq,
        })
        .unwrap();
        EventView {
            topic: TOPIC_EVENTS_LAGGED.into(),
            seq,
            payload,
        }
    }

    fn record(topic: &str, seq: u64, payload: Value) -> EventRecord {
        EventRecord {
            topic: topic.into(),
            seq,
            payload,
        }
    }

    #[test]
    fn subscription_topics_are_explicit() {
        assert_eq!(
            subscription_topics(),
            vec![
                TOPIC_FILES_CHANGED.to_string(),
                TOPIC_GIT_CHANGED.to_string(),
                TOPIC_EVENTS_LAGGED.to_string(),
            ]
        );
    }

    #[test]
    fn files_changed_maps_tree_paths_and_git_flag() {
        let mut cursor = cursor();
        let decision = cursor.on_event(&files_event(
            41,
            11,
            WORKSPACE,
            &["src/new.rs"],
            false,
            true,
        ));
        assert_eq!(
            decision,
            EventDecision::Apply(ServerEventAction::Files(WatchBatch {
                paths: vec!["src/new.rs".into()],
                tree_paths: vec!["src/new.rs".into()],
                overflow: false,
                git_changed: true,
            }))
        );
        assert_eq!(cursor.last_seq, 41);
        assert_eq!(cursor.generation, 11);
    }

    #[test]
    fn files_content_edits_without_tree_changes_reach_search() {
        let mut cursor = cursor();
        let mut event = files_event(41, 11, WORKSPACE, &[], false, false);
        event.payload["paths"] = serde_json::json!(["src/edited.rs"]);
        assert_eq!(
            cursor.on_event(&event),
            EventDecision::Apply(ServerEventAction::Files(WatchBatch {
                paths: vec!["src/edited.rs".into()],
                ..Default::default()
            }))
        );
    }

    #[test]
    fn files_changed_overflow_reloads_all_loaded_dirs() {
        let mut cursor = cursor();
        let decision = cursor.on_event(&files_event(41, 12, WORKSPACE, &[], true, false));
        assert_eq!(
            decision,
            EventDecision::Apply(ServerEventAction::Files(WatchBatch {
                paths: Vec::new(),
                tree_paths: Vec::new(),
                overflow: true,
                git_changed: false,
            }))
        );
        assert_eq!(cursor.last_seq, 41);
        assert_eq!(cursor.generation, 12);
    }

    #[test]
    fn files_changed_without_tree_or_git_advances_but_does_nothing() {
        let mut cursor = cursor();
        let decision = cursor.on_event(&files_event(41, 11, WORKSPACE, &[], false, false));
        assert_eq!(decision, EventDecision::Ignore);
        assert_eq!(cursor.last_seq, 41);
        assert_eq!(cursor.generation, 11);
    }

    #[test]
    fn git_changed_refreshes_git() {
        let mut cursor = cursor();
        assert_eq!(
            cursor.on_event(&git_event(41, 12, WORKSPACE)),
            EventDecision::Apply(ServerEventAction::Git)
        );
        assert_eq!(cursor.last_seq, 41);
        assert_eq!(cursor.generation, 12);
    }

    #[test]
    fn events_lagged_replays_from_last_applied_sequence() {
        let mut cursor = cursor();
        assert!(matches!(
            cursor.on_event(&files_event(41, 11, WORKSPACE, &["a.txt"], false, false)),
            EventDecision::Apply(_)
        ));
        assert_eq!(cursor.last_seq, 41);
        // The lag notice's own sequence is the newest omitted event; the
        // replay must start after the last applied event instead.
        assert_eq!(
            cursor.on_event(&lagged_event(50, WORKSPACE)),
            EventDecision::Backfill { after_seq: 41 }
        );
        assert_eq!(cursor.last_seq, 41);
    }

    #[test]
    fn foreign_workspace_and_stale_generation_are_ignored() {
        let mut cursor = cursor();
        assert_eq!(
            cursor.on_event(&files_event(41, 11, "ws-other", &["a.txt"], false, true)),
            EventDecision::Ignore
        );
        assert_eq!(
            cursor.on_event(&git_event(41, 11, "ws-other")),
            EventDecision::Ignore
        );
        assert_eq!(
            cursor.on_event(&lagged_event(41, "ws-other")),
            EventDecision::Ignore
        );
        // A generation older than the subscription baseline is a late event
        // from before this subscription.
        assert_eq!(
            cursor.on_event(&files_event(41, 10, WORKSPACE, &["a.txt"], false, true)),
            EventDecision::Ignore
        );
        assert_eq!(cursor.last_seq, 40);
        assert_eq!(cursor.generation, 11);

        assert_eq!(
            cursor.on_event(&git_event(41, 12, WORKSPACE)),
            EventDecision::Apply(ServerEventAction::Git)
        );
        // A lower generation than one already applied is also stale.
        assert_eq!(
            cursor.on_event(&git_event(42, 11, WORKSPACE)),
            EventDecision::Ignore
        );
        assert_eq!(cursor.last_seq, 41);
        assert_eq!(cursor.generation, 12);
    }

    #[test]
    fn duplicate_unknown_and_malformed_events_are_ignored() {
        let mut cursor = cursor();
        assert_eq!(
            cursor.on_event(&files_event(40, 11, WORKSPACE, &["a.txt"], false, true)),
            EventDecision::Ignore
        );
        let malformed = EventView {
            topic: TOPIC_FILES_CHANGED.into(),
            seq: 41,
            payload: json!({ "workspace_id": WORKSPACE }),
        };
        assert_eq!(cursor.on_event(&malformed), EventDecision::Ignore);
        let unknown = EventView {
            topic: "files.upload.progress".into(),
            seq: 42,
            payload: json!({ "workspace_id": WORKSPACE }),
        };
        assert_eq!(cursor.on_event(&unknown), EventDecision::Ignore);
        assert_eq!(cursor.last_seq, 40);
        assert_eq!(cursor.generation, 11);
    }

    #[test]
    fn backfill_replays_events_incrementally_and_advances_cursor() {
        let mut cursor = cursor();
        let result = EventsSinceResult {
            workspace_id: WORKSPACE.into(),
            generation: 13,
            seq: 45,
            events: vec![
                record(
                    TOPIC_FILES_CHANGED,
                    41,
                    serde_json::to_value(FilesChangedPayload {
                        workspace_id: WORKSPACE.into(),
                        generation: 11,
                        paths: vec!["src/a.rs".into()],
                        tree_paths: vec!["src/a.rs".into()],
                        overflow: false,
                        git_changed: true,
                    })
                    .unwrap(),
                ),
                // Already applied before the lag notice.
                record(
                    TOPIC_FILES_CHANGED,
                    40,
                    serde_json::to_value(FilesChangedPayload {
                        workspace_id: WORKSPACE.into(),
                        generation: 11,
                        paths: vec!["ignored.rs".into()],
                        tree_paths: vec!["ignored.rs".into()],
                        overflow: false,
                        git_changed: false,
                    })
                    .unwrap(),
                ),
                record(
                    TOPIC_GIT_CHANGED,
                    42,
                    serde_json::to_value(GitChangedPayload {
                        workspace_id: WORKSPACE.into(),
                        generation: 12,
                    })
                    .unwrap(),
                ),
                record(
                    TOPIC_FILES_CHANGED,
                    45,
                    serde_json::to_value(FilesChangedPayload {
                        workspace_id: WORKSPACE.into(),
                        generation: 13,
                        paths: Vec::new(),
                        tree_paths: Vec::new(),
                        overflow: true,
                        git_changed: false,
                    })
                    .unwrap(),
                ),
            ],
            reset: false,
        };
        assert_eq!(
            cursor.on_backfill(&result),
            BackfillDecision::Apply {
                actions: vec![
                    ServerEventAction::Files(WatchBatch {
                        paths: vec!["src/a.rs".into()],
                        tree_paths: vec!["src/a.rs".into()],
                        overflow: false,
                        git_changed: true,
                    }),
                    ServerEventAction::Git,
                    ServerEventAction::Files(WatchBatch {
                        paths: Vec::new(),
                        tree_paths: Vec::new(),
                        overflow: true,
                        git_changed: false,
                    }),
                ],
                next_seq: 45,
            }
        );
        assert_eq!(cursor.last_seq, 45);
        assert_eq!(cursor.generation, 13);
    }

    #[test]
    fn backfill_reset_or_older_generation_reloads_snapshots() {
        let mut cursor = cursor();
        let reset = EventsSinceResult {
            workspace_id: WORKSPACE.into(),
            generation: 13,
            seq: 45,
            events: Vec::new(),
            reset: true,
        };
        assert_eq!(
            cursor.on_backfill(&reset),
            BackfillDecision::Reset { next_seq: 45 }
        );
        assert_eq!(cursor.last_seq, 45);
        assert_eq!(cursor.generation, 13);

        let mut cursor = ServerEventCursor::new(WORKSPACE, 12, 40);
        let older = EventsSinceResult {
            workspace_id: WORKSPACE.into(),
            generation: 11,
            seq: 44,
            events: Vec::new(),
            reset: false,
        };
        assert_eq!(
            cursor.on_backfill(&older),
            BackfillDecision::Reset { next_seq: 44 }
        );
        assert_eq!(cursor.last_seq, 44);
        assert_eq!(cursor.generation, 12);
    }

    #[test]
    fn backfill_for_another_workspace_leaves_cursor() {
        let mut cursor = cursor();
        let foreign = EventsSinceResult {
            workspace_id: "ws-other".into(),
            generation: 13,
            seq: 45,
            events: Vec::new(),
            reset: true,
        };
        assert_eq!(cursor.on_backfill(&foreign), BackfillDecision::Ignore);
        assert_eq!(cursor.last_seq, 40);
        assert_eq!(cursor.generation, 11);
    }

    #[test]
    fn backfill_with_bad_record_degrades_to_reset() {
        let mut cursor = cursor();
        let bad = EventsSinceResult {
            workspace_id: WORKSPACE.into(),
            generation: 12,
            seq: 42,
            events: vec![record(
                TOPIC_FILES_CHANGED,
                41,
                serde_json::to_value(FilesChangedPayload {
                    workspace_id: "ws-other".into(),
                    generation: 12,
                    paths: Vec::new(),
                    tree_paths: vec!["a.txt".into()],
                    overflow: false,
                    git_changed: false,
                })
                .unwrap(),
            )],
            reset: false,
        };
        assert_eq!(
            cursor.on_backfill(&bad),
            BackfillDecision::Reset { next_seq: 42 }
        );
        assert_eq!(cursor.last_seq, 42);
        assert_eq!(cursor.generation, 12);
    }

    #[test]
    fn backfill_error_advances_past_the_lag_notice() {
        let mut cursor = cursor();
        cursor.on_backfill_error(50);
        assert_eq!(cursor.last_seq, 50);
        cursor.on_backfill_error(45);
        assert_eq!(cursor.last_seq, 50);
    }

    #[test]
    fn guard_checks_visibility_host_workspace_and_task_generation() {
        let guard = ServerEventGuard {
            ui_workspace_id: WORKSPACE.into(),
            host_generation: 3,
            task_generation: 5,
        };
        assert!(guard_is_current(true, 3, WORKSPACE, 5, &guard));
        assert!(!guard_is_current(false, 3, WORKSPACE, 5, &guard));
        assert!(!guard_is_current(true, 4, WORKSPACE, 5, &guard));
        assert!(!guard_is_current(true, 3, "ws-other", 5, &guard));
        assert!(!guard_is_current(true, 3, WORKSPACE, 6, &guard));
    }
}
