//! Upload/download jobs shown above the FILES tree (S7).
//!
//! The queue is a UI model only: the worker owns the SFTP transfer and reports
//! progress through a channel. Each job carries its own cancellation flag so
//! one failed or slow file never blocks the rest of a drop.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Finished jobs are evicted before this many rows are shown; running jobs are
/// never dropped from the list.
pub(crate) const MAX_JOBS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransferDirection {
    Upload,
    Download,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TransferState {
    Running,
    Finished,
    Failed(String),
    Cancelled,
}

#[derive(Debug)]
pub(crate) struct TransferJob {
    pub id: u64,
    pub direction: TransferDirection,
    pub label: String,
    pub done: u64,
    /// `None` until a directory walk has counted the bytes.
    pub total: Option<u64>,
    pub state: TransferState,
    cancel: Arc<AtomicBool>,
}

impl TransferJob {
    pub(crate) fn is_running(&self) -> bool {
        self.state == TransferState::Running
    }

    pub(crate) fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// Fraction complete in `0.0..=1.0`; `None` while the total is unknown.
    pub(crate) fn fraction(&self) -> Option<f32> {
        let total = self.total.filter(|total| *total > 0)?;
        Some((self.done as f32 / total as f32).clamp(0.0, 1.0))
    }
}

#[derive(Default)]
pub(crate) struct TransferQueue {
    jobs: Vec<TransferJob>,
    next_id: u64,
}

impl TransferQueue {
    pub(crate) fn jobs(&self) -> &[TransferJob] {
        &self.jobs
    }

    pub(crate) fn start(
        &mut self,
        direction: TransferDirection,
        label: String,
        total: Option<u64>,
    ) -> u64 {
        while self.jobs.len() >= MAX_JOBS
            && let Some(index) = self.jobs.iter().position(|job| !job.is_running())
        {
            self.jobs.remove(index);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.jobs.push(TransferJob {
            id,
            direction,
            label,
            done: 0,
            total,
            state: TransferState::Running,
            cancel: Arc::new(AtomicBool::new(false)),
        });
        id
    }

    /// Ask a job to stop. The worker observes the flag between chunks and
    /// reports `Cancelled`; the row stays visible until it does.
    pub(crate) fn cancel(&mut self, id: u64) -> bool {
        let Some(job) = self.jobs.iter().find(|job| job.id == id) else {
            return false;
        };
        if !job.is_running() {
            return false;
        }
        job.cancel.store(true, Ordering::Relaxed);
        true
    }

    pub(crate) fn progress(&mut self, id: u64, done: u64, total: Option<u64>) {
        if let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
            job.done = done;
            if total.is_some() {
                job.total = total;
            }
        }
    }

    pub(crate) fn finish(&mut self, id: u64, state: TransferState) {
        if let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
            job.state = state;
            if let Some(total) = job.total
                && job.done < total
            {
                job.done = total;
            }
        }
    }

    /// Remove jobs that are no longer running, so the strip can be dismissed.
    pub(crate) fn clear_finished(&mut self) {
        self.jobs.retain(TransferJob::is_running);
    }

    /// Remove a job row outright.
    ///
    /// A drag-out that never reached the OS has no transfer to report, so the
    /// row is dropped instead of being left behind as "cancelled".
    pub(crate) fn remove(&mut self, id: u64) -> bool {
        let before = self.jobs.len();
        self.jobs.retain(|job| job.id != id);
        before != self.jobs.len()
    }
}

/// Where a row's upload lands: a directory row receives into itself, a file
/// row into its parent.
pub(crate) fn drop_target_for_row(path: &str, is_dir: bool) -> String {
    if is_dir {
        path.to_string()
    } else {
        path.rsplit_once('/')
            .map(|(parent, _)| parent.to_string())
            .unwrap_or_default()
    }
}

/// Top-level names of a drop that already exist in the target directory.
pub(crate) fn conflicting_names(names: &[String], existing: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| existing.iter().any(|entry| entry == *name))
        .cloned()
        .collect()
}

/// A local file name as a remote entry name. `None` for names that cannot be
/// represented (non-UTF-8), which are reported per item instead.
pub(crate) fn source_name(path: &Path) -> Option<String> {
    path.file_name()?.to_str().map(str::to_string)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UploadPolicy {
    /// Replace an existing remote entry of the same name.
    Overwrite,
    /// Leave an existing remote entry untouched.
    Skip,
}

impl UploadPolicy {
    pub(crate) fn replaces(self) -> bool {
        self == Self::Overwrite
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_job_gets_its_own_cancel_flag() {
        let mut queue = TransferQueue::default();
        let first = queue.start(TransferDirection::Upload, "a".to_string(), Some(10));
        let second = queue.start(TransferDirection::Upload, "b".to_string(), Some(10));
        assert!(queue.cancel(first));
        assert!(
            queue.jobs()[0].cancel_flag().load(Ordering::Relaxed),
            "the first job must be cancelled"
        );
        assert!(!queue.jobs()[1].cancel_flag().load(Ordering::Relaxed));
        assert!(!queue.cancel(second + 100), "an unknown id is ignored");
    }

    #[test]
    fn progress_is_bounded_by_the_reported_total() {
        let mut queue = TransferQueue::default();
        let id = queue.start(TransferDirection::Download, "file".to_string(), None);
        assert_eq!(queue.jobs()[0].fraction(), None);
        queue.progress(id, 5, Some(10));
        assert_eq!(queue.jobs()[0].fraction(), Some(0.5));
        queue.progress(id, 20, Some(10));
        assert_eq!(queue.jobs()[0].fraction(), Some(1.0));
        queue.finish(id, TransferState::Finished);
        assert!(!queue.jobs()[0].is_running());
    }

    #[test]
    fn finished_rows_are_evicted_before_running_ones() {
        let mut queue = TransferQueue::default();
        let ids: Vec<u64> = (0..MAX_JOBS)
            .map(|index| queue.start(TransferDirection::Upload, format!("job {index}"), Some(1)))
            .collect();
        // Nothing finished yet: a new job is still accepted.
        queue.start(TransferDirection::Upload, "extra".to_string(), Some(1));
        assert_eq!(queue.jobs().len(), MAX_JOBS + 1);

        queue.finish(ids[2], TransferState::Finished);
        queue.start(TransferDirection::Upload, "new".to_string(), Some(1));
        assert_eq!(queue.jobs().len(), MAX_JOBS + 1);
        assert!(
            !queue.jobs().iter().any(|job| job.id == ids[2]),
            "the finished row should be the one evicted"
        );
    }

    #[test]
    fn a_directory_row_is_its_own_target_and_a_file_row_uses_the_parent() {
        assert_eq!(drop_target_for_row("src", true), "src");
        assert_eq!(drop_target_for_row("src/main.rs", false), "src");
        assert_eq!(drop_target_for_row("top.txt", false), "");
    }

    #[test]
    fn only_existing_names_are_reported_as_conflicts() {
        let names = vec!["a.txt".to_string(), "b.txt".to_string()];
        let existing = vec!["b.txt".to_string(), "c.txt".to_string()];
        assert_eq!(conflicting_names(&names, &existing), vec!["b.txt"]);
    }

    #[test]
    fn removing_a_job_drops_its_row() {
        let mut queue = TransferQueue::default();
        let staged = queue.start(TransferDirection::Download, "drag".to_string(), None);
        let kept = queue.start(TransferDirection::Upload, "upload".to_string(), Some(4));
        assert!(queue.remove(staged));
        assert_eq!(queue.jobs().len(), 1);
        assert_eq!(queue.jobs()[0].id, kept);
        assert!(!queue.remove(staged), "a removed id is ignored");
    }

    #[test]
    fn clear_finished_keeps_running_jobs() {
        let mut queue = TransferQueue::default();
        let running = queue.start(TransferDirection::Upload, "run".to_string(), Some(1));
        let finished = queue.start(TransferDirection::Upload, "done".to_string(), Some(1));
        queue.finish(finished, TransferState::Finished);
        queue.clear_finished();
        assert_eq!(queue.jobs().len(), 1);
        assert_eq!(queue.jobs()[0].id, running);
    }
}
