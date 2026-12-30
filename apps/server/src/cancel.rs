//! Request-scoped cancellation shared by the reader and connection loop.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// Shared cancellation slot understood by `cob_server_core`: a flag and an
/// optional callback installed while a cancellable search runs.
type CancelSlot = (bool, Option<Box<dyn FnOnce() + Send>>);

/// Cooperative cancellation token for one in-flight job.
#[derive(Clone, Default)]
pub(super) struct Cancellation(Arc<Mutex<CancelSlot>>);

impl Cancellation {
    fn new() -> Self {
        Self::default()
    }

    pub(super) fn signal(&self) -> &Mutex<CancelSlot> {
        &self.0
    }

    pub(super) fn into_signal(self) -> Arc<Mutex<CancelSlot>> {
        self.0
    }

    /// Whether cancellation was already requested.
    pub(super) fn is_cancelled(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .0
    }

    /// Mark the token cancelled and wake any search waiting on it.
    fn cancel(&self) {
        let callback = {
            let mut state = self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.0 = true;
            state.1.take()
        };
        if let Some(callback) = callback {
            callback();
        }
    }
}

/// Thread-safe cancellation table shared between a connection and its
/// transport reader.
///
/// In-flight background requests (`files.search`, `files.find`, read-only Git
/// queries, queued Git writes and `agent.discover`) register a token by request id. A `Cancel`
/// message decoded on the reader thread flips that token immediately instead
/// of waiting for the connection loop. Cancels for ids that have not
/// registered yet are remembered and applied when the request reaches the
/// loop; cancels for unknown or already finished ids have no effect on the
/// connection.
#[derive(Clone, Default)]
pub struct CancelRegistry {
    inner: Arc<Mutex<CancelRegistryState>>,
}

#[derive(Default)]
struct CancelRegistryState {
    active: HashMap<u64, Cancellation>,
    early: HashSet<u64>,
}

impl CancelRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(super) fn assert_empty(&self) {
        let state = self.inner.lock().unwrap();
        assert!(state.active.is_empty(), "active cancels remain");
        assert!(state.early.is_empty(), "early cancels remain");
    }

    /// Request cancellation of request `id`. Safe to call from any thread.
    pub fn cancel(&self, id: u64) {
        let token = {
            let mut state = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match state.active.get(&id) {
                Some(token) => Some(token.clone()),
                None => {
                    state.early.insert(id);
                    None
                }
            }
        };
        if let Some(token) = token {
            token.cancel();
        }
    }

    pub(super) fn cancel_active(&self) {
        // A failed output write can already have dropped pending receivers.
        // Take the tokens first: queued write callbacks re-enter finish().
        let active = {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut state.active)
        };
        for token in active.into_values() {
            token.cancel();
        }
    }
    pub(super) fn register(&self, id: u64) -> Cancellation {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let token = Cancellation::new();
        if state.early.remove(&id) {
            token.cancel();
        }
        state.active.insert(id, token.clone());
        token
    }

    // A cancelled query may outlive its id and a subsequent registration.
    pub(super) fn finish_worker(&self, id: u64, token: &Cancellation) {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if state
            .active
            .get(&id)
            .is_some_and(|active| Arc::ptr_eq(&active.0, &token.0))
        {
            state.active.remove(&id);
        }
    }

    pub(super) fn finish(&self, id: u64) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.active.remove(&id);
        state.early.remove(&id);
    }

    /// Drop a remembered early cancel for an id that has no active background
    /// job. In-flight searches keep their entry until the worker thread
    /// finishes and calls [`Self::finish`]; cancelled pending read-only queries
    /// have their entry cleared by the connection loop.
    pub(super) fn discard_early(&self, id: u64) {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !state.active.contains_key(&id) {
            state.early.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CancelRegistry;

    #[test]
    fn disconnect_takes_all_tokens_before_running_callbacks() {
        let registry = CancelRegistry::new();
        let queued = registry.register(3);
        let search = registry.register(8);
        let observer = registry.clone();
        queued.signal().lock().unwrap().1 = Some(Box::new(move || {
            let state = observer
                .inner
                .try_lock()
                .expect("callback can re-enter the registry");
            assert!(state.active.is_empty());
        }));
        registry.cancel_active();
        assert!(queued.is_cancelled());
        assert!(search.is_cancelled());
        assert!(queued.signal().lock().unwrap().1.is_none());
        registry.assert_empty();
    }
}
