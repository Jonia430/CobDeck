//! Per-workspace generation, Git status cache, bounded event replay and transfer retention.

use super::events::transfer_event_identity;
use super::{CoreEvent, RecordPayload, WatchBatch};
use crate::error::CoreError;
use cob_server_protocol::{
    EventsSinceResult, FilesChangedPayload, GitChangedPayload, GitStatusResult,
    TOPIC_FILES_CHANGED, TOPIC_GIT_CHANGED,
};
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Maximum number of events retained per workspace for `events.since`.
pub const EVENT_LOG_LIMIT: usize = 256;
// File-only workloads can borrow the entire log until other topics need space.
const FILE_CHANGE_SOFT_LIMIT: usize = EVENT_LOG_LIMIT * 7 / 8;
/// Default maximum number of transfer `progress` snapshots
/// (`files.upload.progress` and `files.download.progress` together) retained
/// in one workspace event log for `events.since` replay. Retained snapshots are
/// also coalesced to one per active transfer, so this quota bounds progress
/// entries left behind by unusual event streams. Override with
/// [`super::Core::with_transfer_progress_log_limit`].
pub const TRANSFER_PROGRESS_LOG_LIMIT: usize = 32;
/// Default maximum number of transfer lifecycle events (`started`, `completed`
/// and `cancelled` for uploads and downloads together) retained in one
/// workspace event log for `events.since` replay. Lifecycle events are never
/// coalesced, so this quota bounds them independently from retained progress
/// snapshots and non-transfer events. Override with
/// [`super::Core::with_transfer_lifecycle_log_limit`].
pub const TRANSFER_LIFECYCLE_LOG_LIMIT: usize = 64;

/// How long an immediate `git.changed` event suppresses a following
/// metadata-only watcher `git.changed` duplicate.
const GIT_EVENT_DEDUPE_WINDOW: Duration = Duration::from_secs(10);

fn is_retained_progress(record: &RecordPayload) -> bool {
    matches!(
        transfer_event_identity(&record.topic, &record.payload),
        Some(("progress", _))
    )
}

fn is_retained_progress_for(record: &RecordPayload, topic: &str, transfer_id: &str) -> bool {
    record.topic == topic
        && matches!(
            transfer_event_identity(&record.topic, &record.payload),
            Some(("progress", id)) if id == transfer_id
        )
}

fn is_retained_lifecycle(record: &RecordPayload) -> bool {
    matches!(
        transfer_event_identity(&record.topic, &record.payload),
        Some((state, _)) if state != "progress"
    )
}

fn oldest_progress_index(log: &VecDeque<RecordPayload>) -> Option<usize> {
    log.iter().position(is_retained_progress)
}

fn oldest_lifecycle_index(log: &VecDeque<RecordPayload>) -> Option<usize> {
    log.iter().position(is_retained_lifecycle)
}

/// Drop the oldest retained transfer progress snapshots until the per-workspace
/// quota `limit` is met again. Upload and download progress snapshots share the
/// same quota.
fn trim_progress_log(log: &mut VecDeque<RecordPayload>, limit: usize) {
    trim_transfer_log(log, limit, is_retained_progress);
}

/// Drop the oldest retained transfer lifecycle events until the per-workspace
/// quota `limit` is met again. Upload and download lifecycle events share the
/// same quota, independent from progress snapshots and non-transfer events.
fn trim_lifecycle_log(log: &mut VecDeque<RecordPayload>, limit: usize) {
    trim_transfer_log(log, limit, is_retained_lifecycle);
}

fn trim_transfer_log(
    log: &mut VecDeque<RecordPayload>,
    limit: usize,
    is_retained: fn(&RecordPayload) -> bool,
) {
    let mut count = log.iter().filter(|record| is_retained(record)).count();
    let mut index = 0;
    while index < log.len() && count > limit {
        if is_retained(&log[index]) {
            log.remove(index);
            count -= 1;
        } else {
            index += 1;
        }
    }
}

pub(super) struct WorkspaceState {
    id: String,
    generation: AtomicU64,
    seq: AtomicU64,
    log: Mutex<VecDeque<RecordPayload>>,
    // Updated and read under the log lock, including for interior evictions.
    last_evicted_file_seq: AtomicU64,
    /// Shared upload/download progress snapshot quota for this workspace.
    transfer_progress_log_limit: usize,
    /// Shared upload/download lifecycle event quota for this workspace.
    transfer_lifecycle_log_limit: usize,
    /// Cached `git status` keyed by workspace generation. Watcher batches
    /// advance the generation; direct file mutations clear the entry.
    git_status: Mutex<Option<(u64, GitStatusResult)>>,
    /// Time of the latest immediate `git.changed` event. The next watcher
    /// batch of `.git/` metadata only suppresses its duplicate `git.changed`.
    pending_git_notice: Mutex<Option<Instant>>,
}

impl WorkspaceState {
    #[cfg(test)]
    pub(super) fn new(id: String) -> Self {
        Self::with_transfer_log_limits(
            id,
            TRANSFER_PROGRESS_LOG_LIMIT,
            TRANSFER_LIFECYCLE_LOG_LIMIT,
        )
    }

    #[cfg(test)]
    fn with_transfer_progress_log_limit(id: String, limit: usize) -> Self {
        Self::with_transfer_log_limits(id, limit, TRANSFER_LIFECYCLE_LOG_LIMIT)
    }

    #[cfg(test)]
    fn with_transfer_lifecycle_log_limit(id: String, limit: usize) -> Self {
        Self::with_transfer_log_limits(id, TRANSFER_PROGRESS_LOG_LIMIT, limit)
    }

    pub(super) fn with_transfer_log_limits(
        id: String,
        progress_limit: usize,
        lifecycle_limit: usize,
    ) -> Self {
        Self {
            id,
            generation: AtomicU64::new(0),
            seq: AtomicU64::new(0),
            log: Mutex::new(VecDeque::new()),
            last_evicted_file_seq: AtomicU64::new(0),
            transfer_progress_log_limit: if progress_limit == 0 {
                TRANSFER_PROGRESS_LOG_LIMIT
            } else {
                progress_limit
            },
            transfer_lifecycle_log_limit: if lifecycle_limit == 0 {
                TRANSFER_LIFECYCLE_LOG_LIMIT
            } else {
                lifecycle_limit
            },
            git_status: Mutex::new(None),
            pending_git_notice: Mutex::new(None),
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub(super) fn seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    pub(super) fn cached_git_status(
        &self,
        generation: u64,
        compute: impl FnOnce() -> Result<GitStatusResult, CoreError>,
    ) -> Result<GitStatusResult, CoreError> {
        {
            let cache = self
                .git_status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((cached_generation, result)) = cache.as_ref()
                && *cached_generation == generation
            {
                return Ok(result.clone());
            }
        }
        let result = compute()?;
        let mut cache = self
            .git_status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cache = Some((generation, result.clone()));
        Ok(result)
    }

    pub(super) fn invalidate_git_status(&self) {
        let mut cache = self
            .git_status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cache = None;
    }

    pub(super) fn append_events(&self, pending: Vec<(String, Value)>) -> Vec<CoreEvent> {
        let mut log = self
            .log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut events = Vec::with_capacity(pending.len());
        for (topic, payload) in pending {
            let transfer_meta = transfer_event_identity(&topic, &payload).map(|(kind, id)| {
                (
                    kind == "progress",
                    kind == "completed" || kind == "cancelled",
                    id.to_string(),
                )
            });
            let is_progress = transfer_meta.as_ref().is_some_and(|meta| meta.0);
            let is_terminal = transfer_meta.as_ref().is_some_and(|meta| meta.1);
            let is_lifecycle = transfer_meta.is_some() && !is_progress;
            if is_progress || is_terminal {
                let transfer_id = &transfer_meta.as_ref().expect("transfer event").2;
                // Keep at most one retained progress snapshot per transfer; a
                // terminal event supersedes it.
                log.retain(|record| !is_retained_progress_for(record, &topic, transfer_id));
            }
            let mut retain_in_log = true;
            if is_progress && log.len() >= EVENT_LOG_LIMIT {
                if let Some(index) = oldest_progress_index(&log) {
                    log.remove(index);
                } else {
                    // Keep the log full of non-progress events instead of
                    // evicting them for a best-effort progress snapshot.
                    retain_in_log = false;
                }
            } else if is_lifecycle && log.len() >= EVENT_LOG_LIMIT {
                if let Some(index) = oldest_lifecycle_index(&log) {
                    log.remove(index);
                } else {
                    // A full log of ordinary or progress events is never
                    // evicted for a transfer lifecycle event.
                    retain_in_log = false;
                }
            }
            let seq = self.seq.fetch_add(1, Ordering::AcqRel) + 1;
            let record = RecordPayload {
                topic,
                seq,
                payload,
            };
            if retain_in_log {
                log.push_back(record.clone());
                if is_progress {
                    trim_progress_log(&mut log, self.transfer_progress_log_limit);
                } else if is_lifecycle {
                    trim_lifecycle_log(&mut log, self.transfer_lifecycle_log_limit);
                }
                if log.len() > EVENT_LOG_LIMIT {
                    let is_file = |r: &RecordPayload| r.topic == TOPIC_FILES_CHANGED;
                    let index = if is_file(&record)
                        && !is_file(&log[0])
                        && log.iter().filter(|r| is_file(r)).count() > FILE_CHANGE_SOFT_LIMIT
                    {
                        log.iter()
                            .position(is_file)
                            .expect("just appended file event")
                    } else {
                        0
                    };
                    let removed = log.remove(index).expect("overflowing log");
                    if is_file(&removed) {
                        self.last_evicted_file_seq
                            .store(removed.seq, Ordering::Relaxed);
                    }
                }
            }
            events.push(CoreEvent {
                workspace_id: self.id.clone(),
                record,
            });
        }
        events
    }

    pub(super) fn publish_batch(&self, batch: &WatchBatch) -> Vec<CoreEvent> {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let suppress_git_event = batch.git_changed && self.consume_git_notice(batch);
        let git_changed = batch.git_changed && !suppress_git_event;
        let files_payload = FilesChangedPayload {
            workspace_id: self.id.clone(),
            generation,
            paths: batch.paths.clone(),
            tree_paths: batch.tree_paths.clone(),
            overflow: batch.overflow,
            git_changed,
        };
        let mut pending = vec![(
            TOPIC_FILES_CHANGED.to_string(),
            serde_json::to_value(files_payload).unwrap_or(Value::Null),
        )];
        if git_changed {
            let git_payload = GitChangedPayload {
                workspace_id: self.id.clone(),
                generation,
            };
            pending.push((
                TOPIC_GIT_CHANGED.to_string(),
                serde_json::to_value(git_payload).unwrap_or(Value::Null),
            ));
        }
        self.append_events(pending)
    }

    /// Return true when a recent immediate `git.changed` already covers this
    /// batch: every changed path is Git metadata and the notice is still fresh.
    fn consume_git_notice(&self, batch: &WatchBatch) -> bool {
        let notice = self
            .pending_git_notice
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let Some(at) = notice else {
            return false;
        };
        if at.elapsed() > GIT_EVENT_DEDUPE_WINDOW || batch.overflow || batch.paths.is_empty() {
            return false;
        }
        batch
            .paths
            .iter()
            .all(|path| path == ".git" || path.starts_with(".git/"))
    }

    /// Publish a `git.changed` event immediately after a successful Git
    /// mutation, advancing the generation so caches invalidate without waiting
    /// for the debounced file watcher batch.
    pub(super) fn publish_git_change(&self) -> Vec<CoreEvent> {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        *self
            .pending_git_notice
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
        let payload = GitChangedPayload {
            workspace_id: self.id.clone(),
            generation,
        };
        self.append_events(vec![(
            TOPIC_GIT_CHANGED.to_string(),
            serde_json::to_value(payload).unwrap_or(Value::Null),
        )])
    }

    pub(super) fn events_since(&self, after_seq: u64, topics: &[String]) -> EventsSinceResult {
        let log = self
            .log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let generation = self.generation();
        let current_seq = self.seq();
        let wants_files = topics.is_empty() || topics.iter().any(|t| t == TOPIC_FILES_CHANGED);
        let mut reset = after_seq > current_seq
            || (wants_files && after_seq < self.last_evicted_file_seq.load(Ordering::Relaxed));
        if !reset
            && after_seq < current_seq
            && let Some(front) = log.front()
        {
            // `after_seq + 1` must still be retained for a gapless replay.
            // Retention is checked against the whole log; a topic filter can
            // still reset conservatively when other topics overflowed.
            if after_seq.checked_add(1).is_none_or(|next| front.seq > next) {
                reset = true;
            }
        }
        let wanted: HashSet<&str> = topics.iter().map(String::as_str).collect();
        let events = if reset {
            Vec::new()
        } else {
            log.iter()
                .filter(|record| record.seq > after_seq)
                .filter(|record| wanted.is_empty() || wanted.contains(record.topic.as_str()))
                .map(|record| cob_server_protocol::EventRecord {
                    topic: record.topic.clone(),
                    seq: record.seq,
                    payload: record.payload.clone(),
                })
                .collect()
        };
        EventsSinceResult {
            workspace_id: self.id.clone(),
            generation,
            seq: current_seq,
            events,
            reset,
        }
    }
}

#[cfg(test)]
mod tests;
