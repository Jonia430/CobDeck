//! Shared FIFO for remote Git writes and per-repository serialization for every mutation.

use super::{Core, WorkspaceHandle};
use crate::error::CoreError;
use crate::search::CancelSignal;
use cob_server_protocol::{
    ErrorCode, METHOD_GIT_BRANCH_CREATE, METHOD_GIT_BRANCH_DELETE, METHOD_GIT_BRANCH_SWITCH,
    METHOD_GIT_CHERRY_PICK, METHOD_GIT_COMMIT, METHOD_GIT_DISCARD, METHOD_GIT_MERGE,
    METHOD_GIT_PUSH, METHOD_GIT_REBASE, METHOD_GIT_STAGE, METHOD_GIT_UNSTAGE, ProtocolError,
};
use serde_json::Value;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const GIT_WRITES: &[&str] = &[
    cob_server_protocol::METHOD_GIT_WORKTREE_CREATE,
    cob_server_protocol::METHOD_GIT_ACTION,
    METHOD_GIT_STAGE,
    METHOD_GIT_UNSTAGE,
    METHOD_GIT_DISCARD,
    METHOD_GIT_MERGE,
    METHOD_GIT_REBASE,
    METHOD_GIT_CHERRY_PICK,
    cob_server_protocol::METHOD_GIT_REVERT,
    METHOD_GIT_COMMIT,
    METHOD_GIT_PUSH,
    METHOD_GIT_BRANCH_CREATE,
    METHOD_GIT_BRANCH_SWITCH,
    METHOD_GIT_BRANCH_DELETE,
];

const GIT_QUEUE_LIMIT: usize = 32;

#[derive(Default)]
pub(super) struct GitQueue {
    running: bool,
    waiting: VecDeque<GitWrite>,
}

struct GitWrite {
    method: String,
    params: Value,
    signal: Arc<CancelSignal>,
    complete: Box<dyn FnOnce(Result<Value, ProtocolError>) + Send>,
}

fn cancelled_write() -> ProtocolError {
    ProtocolError::new(ErrorCode::Cancelled, "Git write cancelled before execution")
}

impl Core {
    pub fn is_git_write(method: &str) -> bool {
        GIT_WRITES.contains(&method)
    }

    /// Remote writes share one FIFO across connections. Repository discovery,
    /// locking, cache lookup and mutation all happen off the transport thread.
    pub fn enqueue_git_write(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
        signal: Arc<CancelSignal>,
        complete: impl FnOnce(Result<Value, ProtocolError>) + Send + 'static,
    ) -> Result<(), ProtocolError> {
        if !Self::is_git_write(method) {
            return Err(ProtocolError::new(
                ErrorCode::InvalidParams,
                "expected Git write",
            ));
        }
        let mut slot = signal.lock().unwrap_or_else(|e| e.into_inner());
        if slot.0 {
            return Err(cancelled_write());
        }
        let mut queue = self.git_queue.lock().unwrap_or_else(|e| e.into_inner());
        if queue.waiting.len() >= GIT_QUEUE_LIMIT {
            return Err(ProtocolError::new(
                ErrorCode::Conflict,
                "Git write queue full",
            ));
        }
        if !queue.running {
            let core = self.clone();
            std::thread::Builder::new()
                .name("git-writes".into())
                .spawn(move || core.drain_git_writes())
                .map_err(|e| ProtocolError::new(ErrorCode::Internal, e.to_string()))?;
            queue.running = true;
        }
        let weak = Arc::downgrade(self);
        let key = Arc::downgrade(&signal);
        slot.1 = Some(Box::new(move || {
            let (Some(core), Some(key)) = (weak.upgrade(), key.upgrade()) else {
                return;
            };
            let removed = {
                let mut queue = core.git_queue.lock().unwrap_or_else(|e| e.into_inner());
                queue
                    .waiting
                    .iter()
                    .position(|job| Arc::ptr_eq(&job.signal, &key))
                    .and_then(|index| queue.waiting.remove(index))
            };
            if let Some(job) = removed {
                (job.complete)(Err(cancelled_write()));
            }
        }));
        queue.waiting.push_back(GitWrite {
            method: method.into(),
            params: params.clone(),
            signal: signal.clone(),
            complete: Box::new(complete),
        });
        Ok(())
    }

    fn drain_git_writes(&self) {
        loop {
            let job = {
                let mut queue = self.git_queue.lock().unwrap_or_else(|e| e.into_inner());
                let Some(job) = queue.waiting.pop_front() else {
                    queue.running = false;
                    return;
                };
                job
            };
            // Claim execution under the same lock as Cancel. Once claimed,
            // always report the actual result, even if the client times out.
            let cancelled = {
                let mut slot = job.signal.lock().unwrap_or_else(|e| e.into_inner());
                slot.1.take();
                slot.0
            };
            let result = if cancelled {
                Err(cancelled_write())
            } else {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.call(&job.method, &job.params)
                }))
                .unwrap_or_else(|_| {
                    Err(ProtocolError::new(
                        ErrorCode::Internal,
                        "Git write panicked",
                    ))
                })
            };
            (job.complete)(result);
        }
    }

    /// Run one Git mutation while holding the per-repository write lock. The
    /// lock is keyed by the repository's git directory so two workspace roots
    /// inside the same repository serialize their index writes.
    pub(super) fn with_git_write<T>(
        &self,
        workspace_id: &str,
        run: impl FnOnce(&WorkspaceHandle) -> Result<T, CoreError>,
    ) -> Result<T, ProtocolError> {
        let workspace = self.workspace(workspace_id).map_err(ProtocolError::from)?;
        let lock = {
            let key = git_repository_key(&workspace.root);
            let mut inner = self.lock_inner();
            inner
                .git_locks
                .entry(key)
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let outcome = run(&workspace);
        if outcome.is_ok() {
            workspace.fs.invalidate_search(&[]);
            // A successful mutation changes repository state immediately;
            // publish the event instead of waiting for the file watcher.
            let events = workspace.state.publish_git_change();
            self.broadcast.publish(events);
        }
        outcome.map_err(ProtocolError::from)
    }

    pub(super) fn git_writes_running(&self) -> bool {
        self.git_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running
    }
}

fn git_repository_key(root: &Path) -> PathBuf {
    let key = gix::discover(root)
        .ok()
        .map(|repo| repo.git_dir().to_path_buf())
        .unwrap_or_else(|| root.to_path_buf());
    std::fs::canonicalize(&key).unwrap_or(key)
}
