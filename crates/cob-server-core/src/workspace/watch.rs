//! Native filesystem access, search-index invalidation and coalesced change batches.

use cob_fs::LocalFs;
use cob_search::SearchIndex;
use notify::{RecursiveMode, Watcher};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// Quiet window used to merge one filesystem burst into a single batch.
const WATCH_QUIET_DURATION: Duration = Duration::from_millis(350);
/// Limit coalescing latency even when the receiver never runs out of events.
const WATCH_MAX_WAIT: Duration = Duration::from_secs(1);

/// Cap on distinct paths collected from one burst before signalling overflow.
const MAX_WATCH_PATHS: usize = 4096;

enum WatchMessage {
    Event(notify::Result<notify::Event>),
    Stop,
}

/// Native filesystem root shared by the daemon and in-process desktop.
/// Opening an external file should never start a watcher. Both hosts hold
/// a separate subscription for the desired lifetime.
#[derive(Clone)]
pub struct NativeWorkspace {
    local: LocalFs,
    // The watcher owns the index. An unwatched workspace must not reuse
    // snapshots across searches (e.g. after hiding the local file dock).
    search: Arc<Mutex<std::sync::Weak<SearchIndex>>>,
}

impl std::ops::Deref for NativeWorkspace {
    type Target = LocalFs;
    fn deref(&self) -> &LocalFs {
        &self.local
    }
}

impl NativeWorkspace {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, cob_fs::FsError> {
        Ok(Self {
            local: LocalFs::new(root)?,
            search: Arc::default(),
        })
    }

    pub fn search_index(&self) -> Arc<SearchIndex> {
        self.search
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .upgrade()
            .unwrap_or_else(|| Arc::new(SearchIndex::new(self.root())))
    }

    /// Publish known changes before returning a successful mutation. Empty
    /// paths signal an unbounded change such as switching branches.
    pub fn invalidate_search(&self, paths: &[String]) {
        if let Some(index) = self
            .search
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .upgrade()
        {
            index.invalidate(paths, true, paths.is_empty());
        }
    }

    /// The sink runs on the coalescing worker, outside the notify callback.
    pub fn watch(&self, sink: impl FnMut(WatchBatch) + Send + 'static) -> Option<WorkspaceWatcher> {
        let index = Arc::new(SearchIndex::new(self.root()));
        let watcher = start_watcher(self.root(), index.clone(), sink)?;
        *self.search.lock().unwrap_or_else(|p| p.into_inner()) = Arc::downgrade(&index);
        Some(watcher)
    }
}

/// Drop to stop this subscription, including its debounce worker.
pub struct WorkspaceWatcher {
    stop_tx: Option<mpsc::Sender<WatchMessage>>,
    _watcher: notify::RecommendedWatcher,
}

impl Drop for WorkspaceWatcher {
    fn drop(&mut self) {
        if let Some(stop) = self.stop_tx.take() {
            let _ = stop.send(WatchMessage::Stop);
        }
    }
}

fn start_watcher(
    root: &Path,
    index: Arc<SearchIndex>,
    sink: impl FnMut(WatchBatch) + Send + 'static,
) -> Option<WorkspaceWatcher> {
    let (msg_tx, msg_rx) = mpsc::channel();
    let callback_tx = msg_tx.clone();
    let index_root = root.to_path_buf();
    let mut watcher =
        match notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
            // Invalidate before the 350 ms UI debounce, even during sustained writes.
            match &result {
                Ok(event) if event.need_rescan() => index.invalidate(&[], false, true),
                Ok(event) if !matches!(event.kind, notify::EventKind::Access(_)) => {
                    let structural = !matches!(
                        event.kind,
                        notify::EventKind::Modify(notify::event::ModifyKind::Data(_))
                    );
                    let paths: Vec<_> = event
                        .paths
                        .iter()
                        .filter_map(|path| path.strip_prefix(&index_root).ok())
                        .map(|path| path.to_string_lossy().replace('\\', "/"))
                        .collect();
                    index.invalidate(&paths, structural, paths.is_empty());
                }
                Err(_) => index.invalidate(&[], false, true),
                // Reads must not keep resetting the quiet window for writes.
                _ => return,
            }
            let _ = callback_tx.send(WatchMessage::Event(result));
        }) {
            Ok(watcher) => watcher,
            Err(error) => {
                log::warn!("workspace watcher for {}: {error}", root.display());
                return None;
            }
        };
    if let Err(error) = watcher.watch(root, RecursiveMode::Recursive) {
        log::warn!("workspace watcher {}: {error}", root.display());
        return None;
    }
    let watch_root = root.to_path_buf();
    let spawn = std::thread::Builder::new()
        .name("cobdeck-workspace-watch".to_string())
        .spawn(move || {
            run_watch_loop(msg_rx, watch_root, sink);
        });
    if let Err(error) = spawn {
        log::warn!("workspace watcher thread: {error}");
        return None;
    }
    Some(WorkspaceWatcher {
        stop_tx: Some(msg_tx),
        _watcher: watcher,
    })
}

fn watch_batch_wait(first: Instant, last: Instant, now: Instant) -> Duration {
    let deadline = (first + WATCH_MAX_WAIT).min(last + WATCH_QUIET_DURATION);
    deadline.saturating_duration_since(now)
}

fn run_watch_loop(
    msg_rx: mpsc::Receiver<WatchMessage>,
    watch_root: PathBuf,
    mut sink: impl FnMut(WatchBatch),
) {
    loop {
        let first = match msg_rx.recv() {
            Ok(WatchMessage::Event(event)) => event,
            Ok(WatchMessage::Stop) | Err(_) => return,
        };
        let Some(batch) = collect_watch_batch(
            &watch_root,
            first,
            |wait| msg_rx.recv_timeout(wait),
            Instant::now,
        ) else {
            return;
        };
        if !batch.paths.is_empty() || batch.overflow {
            sink(batch);
        }
    }
}

/// A stop or disconnect abandons the batch when its workspace has gone away.
/// The clock and timed receive can also be driven by a synthetic event stream.
fn collect_watch_batch(
    root: &Path,
    first: notify::Result<notify::Event>,
    mut receive: impl FnMut(Duration) -> Result<WatchMessage, mpsc::RecvTimeoutError>,
    now: impl Fn() -> Instant,
) -> Option<WatchBatch> {
    let started = now();
    let mut last = started;
    let mut paths = HashSet::new();
    let mut tree_paths = HashSet::new();
    let mut overflow = false;
    collect_watch_event(first, &mut paths, &mut tree_paths, &mut overflow);
    loop {
        let wait = watch_batch_wait(started, last, now());
        // A zero timeout can still dequeue a message from a busy channel.
        if wait.is_zero() {
            break;
        }
        match receive(wait) {
            Ok(WatchMessage::Event(event)) => {
                last = now();
                collect_watch_event(event, &mut paths, &mut tree_paths, &mut overflow);
            }
            Ok(WatchMessage::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(mpsc::RecvTimeoutError::Timeout) => break,
        }
    }
    Some(prepare_watch_batch(root, paths, tree_paths, overflow))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchBatch {
    pub paths: Vec<String>,
    pub tree_paths: Vec<String>,
    pub overflow: bool,
    pub git_changed: bool,
}

fn collect_watch_event(
    result: notify::Result<notify::Event>,
    paths: &mut HashSet<PathBuf>,
    tree_paths: &mut HashSet<PathBuf>,
    overflow: &mut bool,
) {
    match result {
        Ok(event) => {
            // Rescan takes precedence over the event kind and can be pathless.
            *overflow |= event.need_rescan();
            if matches!(event.kind, notify::EventKind::Access(_)) {
                return;
            }
            let structural = !matches!(
                event.kind,
                notify::EventKind::Modify(notify::event::ModifyKind::Data(_))
            );
            for path in event.paths {
                if paths.len() >= MAX_WATCH_PATHS && !paths.contains(&path) {
                    *overflow = true;
                    continue;
                }
                if structural {
                    tree_paths.insert(path.clone());
                }
                paths.insert(path);
            }
        }
        Err(error) => {
            *overflow = true;
            log::debug!("workspace watcher event error: {error}");
        }
    }
}

fn prepare_watch_batch(
    root: &Path,
    paths: HashSet<PathBuf>,
    tree_paths: HashSet<PathBuf>,
    overflow: bool,
) -> WatchBatch {
    fn relative_paths(root: &Path, paths: HashSet<PathBuf>) -> Vec<String> {
        let mut relative = Vec::new();
        for path in paths {
            let Ok(stripped) = path.strip_prefix(root) else {
                continue;
            };
            let relative_path = stripped.to_string_lossy().replace('\\', "/");
            if relative_path.is_empty() {
                continue;
            }
            relative.push(relative_path);
        }
        relative.sort_unstable();
        relative.dedup();
        relative
    }
    let paths = relative_paths(root, paths);
    let tree_paths = relative_paths(root, tree_paths);
    let git_changed = !paths.is_empty() || overflow;
    WatchBatch {
        paths,
        tree_paths,
        overflow,
        git_changed,
    }
}

#[cfg(test)]
mod tests;
