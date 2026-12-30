//! Fan out live workspace events, coalesce progress and report subscriber lag.

use cob_server_protocol::{TOPIC_FILES_DOWNLOAD_PROGRESS, TOPIC_FILES_UPLOAD_PROGRESS};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

/// Maximum number of live events queued for one connection before older
/// events are dropped and a lag notice is recorded.
pub const EVENT_QUEUE_LIMIT: usize = 256;

/// Event pushed by the core to transports for live subscribers.
#[derive(Clone, Debug, PartialEq)]
pub struct CoreEvent {
    pub workspace_id: String,
    pub record: RecordPayload,
}

/// One event record with a typed JSON payload.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordPayload {
    pub topic: String,
    pub seq: u64,
    pub payload: Value,
}

type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// Live event stream for one connection. The queue is bounded: when a slow
/// consumer lets it fill, further events are dropped and counted per workspace
/// so the next drain can report a lag notice instead of growing without bound.
pub struct EventStream {
    state: Arc<Mutex<StreamState>>,
}

/// Result of draining a live event stream.
#[derive(Debug, Default)]
pub struct EventDrain {
    /// Queued events in publication order.
    pub events: Vec<CoreEvent>,
    /// Per-workspace notice about events dropped since the last drain.
    pub lagged: Vec<LaggedEvents>,
}

/// How many events were dropped for one workspace while its stream was full.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaggedEvents {
    pub workspace_id: String,
    pub dropped: u64,
    /// Sequence of the newest dropped event.
    pub seq: u64,
}

#[derive(Default)]
struct StreamState {
    queue: VecDeque<CoreEvent>,
    lagged: BTreeMap<String, LaggedState>,
}

impl StreamState {
    /// Queue one live event. A newer unread `progress` snapshot for the same
    /// upload replaces the queued one in place and moves to the back so the
    /// queue keeps ascending sequence order and slow consumers do not
    /// accumulate intermediate upload snapshots.
    fn push(&mut self, event: CoreEvent) {
        if let Some(key) = progress_coalesce_key(&event)
            && let Some(index) = self
                .queue
                .iter()
                .position(|queued| progress_coalesce_key(queued) == Some(key))
        {
            self.queue.remove(index);
            self.queue.push_back(event);
            return;
        }
        if self.queue.len() < EVENT_QUEUE_LIMIT {
            self.queue.push_back(event);
            return;
        }
        let lag = self
            .lagged
            .entry(event.workspace_id.clone())
            .or_insert(LaggedState { dropped: 0, seq: 0 });
        lag.dropped += 1;
        lag.seq = event.record.seq;
    }
}

/// Extract `(state, transfer_id)` from an upload or download transfer event
/// payload.
pub(super) fn transfer_event_identity<'a>(
    topic: &str,
    payload: &'a Value,
) -> Option<(&'a str, &'a str)> {
    let id_field = match topic {
        TOPIC_FILES_UPLOAD_PROGRESS => "upload_id",
        TOPIC_FILES_DOWNLOAD_PROGRESS => "download_id",
        _ => return None,
    };
    let state = payload.get("state")?.as_str()?;
    let transfer_id = payload.get(id_field)?.as_str()?;
    Some((state, transfer_id))
}

/// Key under which an unread queued transfer `progress` snapshot may be
/// coalesced. Only events whose serialized state is `progress` participate;
/// lifecycle events are always delivered individually.
fn progress_coalesce_key(event: &CoreEvent) -> Option<(&str, &str, &str)> {
    let (state, transfer_id) = transfer_event_identity(&event.record.topic, &event.record.payload)?;
    if state != "progress" {
        return None;
    }
    Some((
        event.workspace_id.as_str(),
        event.record.topic.as_str(),
        transfer_id,
    ))
}

struct LaggedState {
    dropped: u64,
    seq: u64,
}

impl EventStream {
    /// Remove and return queued events plus the accumulated lag notices.
    pub fn drain(&self) -> EventDrain {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let events = state.queue.drain(..).collect();
        let lagged = std::mem::take(&mut state.lagged)
            .into_iter()
            .map(|(workspace_id, lag)| LaggedEvents {
                workspace_id,
                dropped: lag.dropped,
                seq: lag.seq,
            })
            .collect();
        EventDrain { events, lagged }
    }
}

struct Subscriber {
    state: std::sync::Weak<Mutex<StreamState>>,
    wake: Option<WakeCallback>,
}

pub(super) struct Broadcast {
    subscribers: Mutex<Vec<Subscriber>>,
}

impl Broadcast {
    pub(super) fn new() -> Self {
        Self {
            subscribers: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn subscribe(&self, wake: Option<WakeCallback>) -> EventStream {
        let state = Arc::new(Mutex::new(StreamState::default()));
        let mut subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subscribers.retain(|subscriber| subscriber.state.strong_count() > 0);
        subscribers.push(Subscriber {
            state: Arc::downgrade(&state),
            wake,
        });
        EventStream { state }
    }

    pub(super) fn publish(&self, events: Vec<CoreEvent>) {
        if events.is_empty() {
            return;
        }
        let mut subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subscribers.retain(|subscriber| {
            let Some(state) = subscriber.state.upgrade() else {
                return false;
            };
            {
                let mut state = state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                for event in &events {
                    state.push(event.clone());
                }
            }
            if let Some(wake) = &subscriber.wake {
                wake();
            }
            true
        });
    }
}

#[cfg(test)]
mod tests;
