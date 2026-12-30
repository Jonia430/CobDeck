//! Connection-owned background work. Core owns the cross-connection Git FIFO.

use super::cancel::Cancellation;
use super::{CancelRegistry, Connection};
use cob_server_core::Core;
use cob_server_protocol::{self as rpc, ErrorCode, ProtocolError, ServerMessage, write_message};
use std::io::Write;
use std::sync::{
    Arc,
    mpsc::{self, Receiver, TryRecvError},
};

/// Kind of background work tracked by [`PendingJobs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JobKind {
    GitWrite,
    /// `files.search` or `files.find`: the worker cooperates through the
    /// cancellation token and reports `ErrorCode::Cancelled` when stopped.
    Search,
    /// Read-only Git query: Core cooperates with cancellation. The connection
    /// loop answers `Cancel` itself and discards the worker's late result.
    GitQuery,
    /// `agent.discover`: local agent probing runs off the connection loop, so
    /// `Cancel` is answered like a read-only query and a late result is
    /// discarded.
    AgentDiscovery,
}

/// Determines which side completes a cancelled request. Only the connection
/// writes frames, including when a worker has already queued a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CancelPolicy {
    Immediate,
    Cooperative,
    BeforeExecution,
}

impl JobKind {
    /// The runtime role and negotiated capabilities have already been checked.
    /// A method without a worker runs synchronously on the connection or Core.
    pub(super) fn for_method(method: &str) -> Option<Self> {
        match method {
            rpc::METHOD_FILES_SEARCH | rpc::METHOD_FILES_FIND => Some(Self::Search),
            rpc::METHOD_AGENT_DISCOVER => Some(Self::AgentDiscovery),
            rpc::METHOD_GIT_STATUS
            | rpc::METHOD_GIT_DIFF
            | rpc::METHOD_GIT_LOG
            | rpc::METHOD_GIT_SHOW
            | rpc::METHOD_GIT_BRANCHES
            | rpc::METHOD_GIT_REPOSITORY
            | rpc::METHOD_GIT_STASH_SHOW => Some(Self::GitQuery),
            other if Core::is_git_write(other) => Some(Self::GitWrite),
            _ => None,
        }
    }

    pub(super) fn cancel_policy(self) -> CancelPolicy {
        match self {
            Self::GitQuery | Self::AgentDiscovery => CancelPolicy::Immediate,
            Self::Search => CancelPolicy::Cooperative,
            Self::GitWrite => CancelPolicy::BeforeExecution,
        }
    }

    /// The protocol writer splits only oversized patch or text results.
    pub(super) fn uses_git_frames(self) -> bool {
        matches!(self, Self::GitQuery)
    }
}

/// One request running on a worker thread. The response is written only by
/// the connection loop, in the order tasks are observed as finished. Dropping
/// the receiver lets the worker finish its current step and exit without
/// panicking when the connection closes.
pub(super) struct PendingJob {
    pub(super) id: u64,
    pub(super) kind: JobKind,
    pub(super) receiver: Receiver<Result<serde_json::Value, ProtocolError>>,
}

/// Table of background jobs owned by one connection.
#[derive(Default)]
pub(super) struct PendingJobs {
    jobs: Vec<PendingJob>,
}

impl PendingJobs {
    pub(super) fn push(&mut self, job: PendingJob) {
        self.jobs.push(job);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.jobs.len()
    }

    /// Write responses for finished workers and keep still-running jobs.
    pub(super) fn drain_ready<W: Write>(&mut self, out: &mut W) -> Result<(), rpc::FrameError> {
        let jobs = std::mem::take(&mut self.jobs);
        for job in jobs {
            match job.receiver.try_recv() {
                Ok(Ok(value)) if job.kind.uses_git_frames() => {
                    rpc::write_git_result(out, job.id, value)?;
                }
                Ok(Ok(value)) => {
                    write_message(out, &ServerMessage::response_ok(job.id, value))?;
                }
                Ok(Err(error)) => {
                    write_message(out, &ServerMessage::response_err(job.id, error))?;
                }
                Err(TryRecvError::Empty) => {
                    self.jobs.push(job);
                }
                Err(TryRecvError::Disconnected) => {
                    write_message(
                        out,
                        &ServerMessage::response_err(
                            job.id,
                            ProtocolError::new(
                                ErrorCode::Internal,
                                "background worker terminated without a response",
                            ),
                        ),
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Cancel one pending job. A pending read-only query (Git query or agent
    /// discovery) is answered immediately even during a blocking call.
    /// The job and its cancellation entry are removed so
    /// the worker's late result is dropped and never produces a second
    /// response. Pending searches stay with their cooperatively cancelled
    /// worker, and unknown or finished ids are a no-op returning `false`.
    pub(super) fn cancel<W: Write>(
        &mut self,
        id: u64,
        cancel_registry: &CancelRegistry,
        out: &mut W,
    ) -> Result<bool, rpc::FrameError> {
        if self
            .jobs
            .iter()
            .any(|job| job.id == id && job.kind.cancel_policy() == CancelPolicy::BeforeExecution)
        {
            // Remove a write only while it is waiting in Core's FIFO. Its
            // completion callback owns the single response in either case.
            cancel_registry.cancel(id);
        }
        let Some(position) = self
            .jobs
            .iter()
            .position(|job| job.id == id && job.kind.cancel_policy() == CancelPolicy::Immediate)
        else {
            return Ok(false);
        };
        let job = self.jobs.remove(position);
        cancel_registry.cancel(id);
        cancel_registry.finish(id);
        // Drop the receiver explicitly so a late worker send fails rather
        // than queueing a result nobody will write.
        drop(job.receiver);
        write_message(
            out,
            &ServerMessage::response_err(
                id,
                ProtocolError::new(ErrorCode::Cancelled, "request cancelled"),
            ),
        )?;
        Ok(true)
    }
}

impl Connection {
    pub(super) fn start_job(
        &mut self,
        id: u64,
        kind: JobKind,
        method: &str,
        params: &serde_json::Value,
    ) -> Option<ServerMessage> {
        match kind {
            JobKind::Search | JobKind::GitQuery => {
                let core = Arc::clone(&self.core);
                let method = method.to_owned();
                let params = params.clone();
                self.spawn_job(id, kind, move |token| {
                    core.call_cancellable(&method, &params, Some(token.signal()))
                });
            }
            JobKind::AgentDiscovery => {
                let core = Arc::clone(&self.core);
                let params = params.clone();
                self.spawn_job(id, kind, move |token| {
                    if token.is_cancelled() {
                        return Err(ProtocolError::new(
                            ErrorCode::Cancelled,
                            "request cancelled",
                        ));
                    }
                    core.call(rpc::METHOD_AGENT_DISCOVER, &params)
                });
            }
            JobKind::GitWrite => {
                let token = self.cancel_registry.register(id);
                let registry = self.cancel_registry.clone();
                let (tx, receiver) = mpsc::channel();
                if let Err(error) = self.core.enqueue_git_write(
                    method,
                    params,
                    token.into_signal(),
                    move |result| {
                        registry.finish(id);
                        let _ = tx.send(result);
                    },
                ) {
                    return Some(ServerMessage::response_err(id, error));
                }
                self.pending.push(PendingJob { id, kind, receiver });
            }
        }
        None
    }

    /// Spawn one background worker. Registration happens before spawning so a
    /// cancel already seen by the reader thread is observed as pre-cancelled.
    /// The worker clears its registry entry when done; only the connection
    /// loop writes responses. There is deliberately no cap on concurrent
    /// workers; each is a plain OS thread that exits once its work completes.
    fn spawn_job<F>(&mut self, id: u64, kind: JobKind, run: F)
    where
        F: FnOnce(Cancellation) -> Result<serde_json::Value, ProtocolError> + Send + 'static,
    {
        let token = self.cancel_registry.register(id);
        let registry = self.cancel_registry.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = run(token.clone());
            registry.finish_worker(id, &token);
            // The connection may already be gone or have answered Cancelled
            // itself; dropping the receiver is the normal way a job is
            // abandoned on close or cancel.
            let _ = tx.send(result);
        });
        self.pending.push(PendingJob {
            id,
            kind,
            receiver: rx,
        });
    }
}
