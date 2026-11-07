//! SFTP transfers for drag-and-drop (S7).
//!
//! Uploads land in the remote directory under the pointer, stream through a
//! temp file and show one progress row per dropped top-level item. Dragging a
//! remote file out of the window stages it locally first and then hands it to
//! the Windows drop loop; the staging directory is removed afterwards.

use super::*;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use cob_remote::RemoteFs;

use crate::drag_out::{self, DragOutcome};
use crate::transfer::{
    TransferDirection, TransferJob, TransferState, UploadPolicy, conflicting_names, source_name,
};

/// A drop whose target names already exist and needs the overwrite answer.
pub(super) struct PendingUploadConflict {
    pub sources: Vec<PathBuf>,
    pub directory: String,
    pub conflicts: Vec<String>,
}

/// A drag-out download that is staging remote content under `staging`.
pub(super) struct DragOutJob {
    pub staging: PathBuf,
    pub cancel: Arc<AtomicBool>,
    /// The transfer row this staging job owns. Completions check it so a
    /// cancelled job cannot remove or clear a newer drag's row.
    pub transfer: u64,
}

impl DragOutJob {
    /// Stop staging and remove the partial copy; used when the window closes
    /// before the OS drag starts.
    pub(super) fn abort(self) {
        self.cancel.store(true, Ordering::Relaxed);
        drag_out::discard(&self.staging);
    }
}

enum TransferEvent {
    Total { id: u64, total: u64 },
    Progress { id: u64, done: u64 },
    Finished { id: u64, state: TransferState },
}

/// How often a transfer callback may wake the UI. `upload_stream` reports every
/// 64 KiB, which is far more often than a progress bar can show.
const PROGRESS_STEP: u64 = 256 * 1024;

/// How long the pointer must stay outside the window before a drag becomes a
/// native one. A quick excursion that comes back is an abandoned gesture: no
/// staging work starts and no progress row is ever shown.
const DRAG_OUT_ARM_DELAY: Duration = Duration::from_millis(220);

fn join_remote(directory: &str, name: &str) -> String {
    if directory.is_empty() {
        name.to_string()
    } else {
        format!("{directory}/{name}")
    }
}

/// Absolute local paths for a drag-out: the payload stores workspace- or
/// repo-relative paths plus their root.
fn local_drag_paths(drag: &FileDrag) -> Vec<PathBuf> {
    let root = PathBuf::from(drag.root.as_str());
    drag.paths
        .iter()
        .map(|path| root.join(path))
        .filter(|path| path.is_absolute())
        .collect()
}

fn last_segment(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Walk a local tree and return its byte size. Symlinks are skipped, matching
/// the transfer itself.
fn local_size(path: &Path) -> u64 {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if metadata.file_type().is_symlink() {
        return 0;
    }
    if metadata.is_file() {
        return metadata.len();
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|entry| local_size(&entry.path()))
        .sum()
}

fn sorted_children(path: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut children: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    children.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
    children
}

impl CobDeckApp {
    /// The remote directory an outer drop with no row target falls back to:
    /// the selected directory, or the selected file's parent.
    fn remote_drop_directory(&self) -> String {
        let selected = self
            .tree
            .selected_path()
            .map(str::to_string)
            .unwrap_or_default();
        if !selected.is_empty() && self.remote_is_dir(&selected) {
            selected
        } else {
            selected
                .rsplit_once('/')
                .map(|(parent, _)| parent.to_string())
                .unwrap_or_default()
        }
    }

    /// Handle a drop of OS files. `target` is the FILES row under the pointer;
    /// `None` falls back to the selected directory, which is also the old
    /// whole-window behaviour. Local windows keep copying into the workspace
    /// root; only a remote window uploads over SFTP.
    pub(super) fn handle_external_drop(
        &mut self,
        paths: Vec<PathBuf>,
        target: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        self.external_drop_row = None;
        let Some(service) = self.files_service() else {
            return;
        };
        if !service.is_remote() {
            self.handle_dropped_files(paths, cx);
            return;
        }
        let directory = target.unwrap_or_else(|| self.remote_drop_directory());
        let mut names = Vec::new();
        for path in &paths {
            match source_name(path) {
                Some(name) => names.push(name),
                None => {
                    self.tree.error = Some(self.tr(
                        "A dropped file name is not valid UTF-8.",
                        "拖入的文件名不是有效的 UTF-8。",
                    ));
                }
            }
        }
        if names.is_empty() {
            cx.notify();
            return;
        }
        let directory_for_task = directory.clone();
        cx.spawn(async move |this, cx| {
            let mut existing = Vec::new();
            for name in &names {
                let destination = join_remote(&directory_for_task, name);
                if service
                    .exists(&destination)
                    .resolve()
                    .await
                    .unwrap_or(false)
                {
                    existing.push(name.clone());
                }
            }
            let conflicts = conflicting_names(&names, &existing);
            let _ = this.update(cx, |this, cx| {
                if conflicts.is_empty() {
                    this.start_upload(paths, directory_for_task.clone(), UploadPolicy::Skip, cx);
                } else {
                    this.pending_upload_conflict = Some(PendingUploadConflict {
                        sources: paths,
                        directory: directory_for_task.clone(),
                        conflicts,
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Answer the upload overwrite dialog.
    pub(super) fn resolve_upload_conflict(&mut self, overwrite: bool, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_upload_conflict.take() else {
            return;
        };
        let policy = if overwrite {
            UploadPolicy::Overwrite
        } else {
            UploadPolicy::Skip
        };
        self.start_upload(pending.sources, pending.directory, policy, cx);
    }

    /// Start one progress row per dropped top-level item. Each row has its own
    /// cancellation flag and its own error, so one bad file does not stop the
    /// rest of the drop.
    pub(super) fn start_upload(
        &mut self,
        sources: Vec<PathBuf>,
        directory: String,
        policy: UploadPolicy,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = self.files_service() else {
            return;
        };
        let Some(remote) = service.remote().cloned() else {
            return;
        };
        if sources.is_empty() {
            return;
        }
        let (tx, rx) = async_channel::unbounded::<TransferEvent>();
        let mut jobs = Vec::new();
        for source in sources {
            let Some(name) = source_name(&source) else {
                continue;
            };
            let destination = join_remote(&directory, &name);
            let id = self.transfers.start(TransferDirection::Upload, name, None);
            let cancel = self
                .transfers
                .jobs()
                .iter()
                .find(|job| job.id == id)
                .map(TransferJob::cancel_flag)
                .unwrap_or_default();
            jobs.push((id, source, destination, cancel));
        }
        if jobs.is_empty() {
            return;
        }
        let directory_for_ui = directory.clone();
        let job_count = jobs.len();
        runtime::runtime().spawn(async move {
            for (id, source, destination, cancel) in jobs {
                let total = local_size(&source);
                let _ = tx.send(TransferEvent::Total { id, total }).await;
                let mut last_sent = 0u64;
                let mut progress = |done: u64| {
                    if done.saturating_sub(last_sent) >= PROGRESS_STEP {
                        last_sent = done;
                        let _ = tx.try_send(TransferEvent::Progress { id, done });
                    }
                };
                let state = match upload_tree(
                    &remote,
                    &source,
                    &destination,
                    policy,
                    &cancel,
                    &mut progress,
                )
                .await
                {
                    Ok(summary) if summary.failed.is_empty() => TransferState::Finished,
                    Ok(summary) => {
                        // A directory can fail hundreds of entries; the row
                        // only shows the first few.
                        let mut message = summary
                            .failed
                            .iter()
                            .take(6)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join("; ");
                        if summary.failed.len() > 6 {
                            message.push_str(&format!(" (+{} more)", summary.failed.len() - 6));
                        }
                        TransferState::Failed(message)
                    }
                    Err(UploadError::Cancelled) => TransferState::Cancelled,
                    Err(UploadError::Message(message)) => TransferState::Failed(message),
                };
                let _ = tx.send(TransferEvent::Finished { id, state }).await;
            }
        });
        cx.spawn(async move |this, cx| {
            let mut remaining = job_count;
            while let Ok(event) = rx.recv().await {
                let finished = matches!(event, TransferEvent::Finished { .. });
                let _ = this.update(cx, |this, cx| {
                    match event {
                        TransferEvent::Total { id, total } => {
                            this.transfers.progress(id, 0, Some(total));
                        }
                        TransferEvent::Progress { id, done } => {
                            this.transfers.progress(id, done, None);
                        }
                        TransferEvent::Finished { id, state } => {
                            this.transfers.finish(id, state);
                        }
                    }
                    cx.notify();
                });
                if finished {
                    remaining -= 1;
                    if remaining == 0 {
                        let _ = this.update(cx, |this, cx| {
                            this.reload_tree(cx);
                            this.refresh_tree_dir(&directory_for_ui, cx);
                            cx.notify();
                        });
                    }
                }
            }
        })
        .detach();
    }

    pub(super) fn cancel_transfer(&mut self, id: u64, cx: &mut Context<Self>) {
        self.transfers.cancel(id);
        cx.notify();
    }

    pub(super) fn clear_finished_transfers(&mut self, cx: &mut Context<Self>) {
        self.transfers.clear_finished();
        cx.notify();
    }

    /// The upload overwrite / skip answer. Existing remote names are never
    /// replaced without this dialog.
    pub(super) fn upload_conflict_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(pending) = self.pending_upload_conflict.as_ref() else {
            return div().into_any_element();
        };
        let mut names = pending.conflicts.clone();
        names.sort();
        names.dedup();
        let shown = names.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
        let more = names.len().saturating_sub(6);
        let detail = if more == 0 {
            shown
        } else {
            format!("{shown} +{more}")
        };
        let count = names.len();
        let directory = if pending.directory.is_empty() {
            self.tr("the workspace root", "工作区根目录").to_string()
        } else {
            pending.directory.clone()
        };
        div()
            .absolute()
            .occlude()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::overlay())
            .child(
                div()
                    .w(px(460.0))
                    .rounded_lg()
                    .bg(rgba(theme::panel()))
                    .border_1()
                    .border_color(rgba(theme::border_strong()))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(self.tr("Names already exist", "名称已存在")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgba(theme::text_secondary()))
                            .child(format!(
                                "{} {count} {} {}",
                                self.tr("Uploading", "上传"),
                                self.tr("item(s) into", "个项目到"),
                                directory,
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(detail),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgba(theme::muted()))
                            .child(self.tr(
                                "Overwrite replaces the remote files. Skip leaves those names untouched and uploads the rest.",
                                "覆盖会替换远程文件；跳过会保留这些名称并上传其余项目。",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("upload-conflict-cancel")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::input_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::border_soft()))
                                    .text_sm()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.pending_upload_conflict = None;
                                        cx.notify();
                                    }))
                                    .child(self.tr("Cancel", "取消")),
                            )
                            .child(
                                div()
                                    .id("upload-conflict-skip")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::accent_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::accent_border()))
                                    .text_sm()
                                    .text_color(rgba(theme::accent()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.resolve_upload_conflict(false, cx);
                                    }))
                                    .child(self.tr("Skip existing", "跳过已有")),
                            )
                            .child(
                                div()
                                    .id("upload-conflict-overwrite")
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(rgba(theme::danger_bg()))
                                    .border_1()
                                    .border_color(rgba(theme::danger()))
                                    .text_sm()
                                    .text_color(rgba(theme::danger()))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.resolve_upload_conflict(true, cx);
                                    }))
                                    .child(self.tr("Overwrite", "覆盖")),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The transfer strip below the FILES tree. It is not a modal: the tree
    /// stays usable while a transfer runs.
    pub(super) fn render_transfers(&self, cx: &mut Context<Self>) -> AnyElement {
        let jobs = self.transfers.jobs();
        if jobs.is_empty() {
            return div().into_any_element();
        }
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut any_finished = false;
        for job in jobs.iter().take(4) {
            any_finished |= !job.is_running();
            let glyph = match job.direction {
                TransferDirection::Upload => "↑",
                TransferDirection::Download => "↓",
            };
            let status: (String, u32) = match &job.state {
                TransferState::Running => match job.fraction() {
                    Some(fraction) => (
                        format!("{}%", (fraction * 100.0).round() as u32),
                        theme::muted(),
                    ),
                    None => ("…".to_string(), theme::muted()),
                },
                TransferState::Finished => ("✓".to_string(), theme::success_text()),
                TransferState::Cancelled => ("–".to_string(), theme::muted()),
                TransferState::Failed(message) => (format!("! {message}"), theme::danger()),
            };
            let label = job.label.clone();
            let state = job.state.clone();
            let id = job.id;
            let row = div()
                .id(SharedString::from(format!("transfer-{id}")))
                .h(px(24.0))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .border_b_1()
                .border_color(rgba(theme::border_soft()))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgba(theme::faint()))
                        .child(glyph),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .truncate()
                        .text_color(rgba(theme::text_secondary()))
                        .child(label),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w(px(150.0))
                        .overflow_hidden()
                        .truncate()
                        .text_color(rgba(status.1))
                        .child(status.0),
                )
                .when(matches!(state, TransferState::Running), |this| {
                    this.child(
                        div()
                            .id(SharedString::from(format!("transfer-cancel-{id}")))
                            .flex_shrink_0()
                            .w(px(18.0))
                            .h(px(18.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .cursor_pointer()
                            .text_color(rgba(theme::muted()))
                            .hover(|style| {
                                style
                                    .bg(rgba(theme::hover()))
                                    .text_color(rgba(theme::text()))
                            })
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.cancel_transfer(id, cx);
                            }))
                            .child("✕"),
                    )
                });
            rows.push(row.into_any_element());
        }
        let hidden = jobs.len().saturating_sub(4);
        let header = div()
            .h(px(20.0))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(rgba(theme::faint()))
            .child(self.tr("TRANSFERS", "传输"))
            .when(hidden > 0, |this| this.child(format!("+{hidden}")))
            .child(div().flex_1())
            .when(any_finished, |this| {
                this.child(
                    div()
                        .id("transfers-clear")
                        .cursor_pointer()
                        .hover(|style| style.text_color(rgba(theme::text())))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.clear_finished_transfers(cx);
                        }))
                        .child(self.tr("Clear", "清除")),
                )
            });
        div()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(rgba(theme::border()))
            .bg(rgba(theme::panel()))
            .child(header)
            .children(rows)
            .into_any_element()
    }

    /// Stop the staging download when the pointer re-enters the window: the
    /// user is back to an in-app drop (a pane path insert or a FILES move) and
    /// the native drag must not take over.
    ///
    /// Nothing has been handed to the OS yet, so the progress row is removed
    /// rather than left behind as a completed or cancelled transfer.
    pub(super) fn cancel_drag_out_staging(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.drag_out.as_ref() {
            job.cancel.store(true, Ordering::Relaxed);
            if self.transfers.remove(job.transfer) {
                cx.notify();
            }
        }
    }

    /// Arm the native handoff after the pointer has left the window.
    ///
    /// Remote selections are staged (downloaded) before the Windows drop loop
    /// starts; local selections are handed to the OS as absolute paths. The
    /// arming delay keeps an accidental out-and-back from starting either.
    pub(super) fn arm_drag_out(
        &mut self,
        drag: FileDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !drag_out::supported() || drag.paths.is_empty() {
            return;
        }
        self.drag_out_seq = self.drag_out_seq.wrapping_add(1);
        let generation = self.drag_out_seq;
        self.drag_out_arm = Some(generation);
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(DRAG_OUT_ARM_DELAY).await;
            let local_paths: Option<Vec<PathBuf>> = this
                .update_in(cx, |this, window, cx| {
                    if this.drag_out_arm != Some(generation) {
                        return None;
                    }
                    this.drag_out_arm = None;
                    if !cx.has_active_drag() {
                        return None;
                    }
                    let position = window.mouse_position();
                    let size = window.bounds().size;
                    let outside = position.x < px(0.0)
                        || position.y < px(0.0)
                        || position.x > size.width
                        || position.y > size.height;
                    if !outside {
                        return None;
                    }
                    if drag.remote {
                        this.begin_drag_out(&drag, window, cx);
                        None
                    } else {
                        // The internal drag must end before the OS takes over.
                        cx.stop_active_drag(window);
                        Some(local_drag_paths(&drag))
                    }
                })
                .ok()
                .flatten();
            if let Some(paths) = local_paths {
                // Outside any `App` borrow: `DoDragDrop` pumps Windows
                // messages and can re-enter GPUI while the drag loop runs.
                if let DragOutcome::Failed(message) = drag_out::drag_files(&paths) {
                    let _ = this.update_in(cx, |this, _window, cx| {
                        this.tree.error = Some(message);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Set which FILES row carries the drop highlight while an OS drag is over
    /// the list. `None` clears it when the pointer leaves the rows.
    pub(super) fn set_external_drop_row(&mut self, row: Option<String>, cx: &mut Context<Self>) {
        if self.external_drop_row != row {
            self.external_drop_row = row;
            cx.notify();
        }
    }

    /// Begin staging a dragged remote selection for a native drag-out. Called
    /// once per drag when the pointer first leaves the window.
    ///
    /// The OLE drag loop runs on the UI thread and blocks; it is deliberately
    /// invoked outside any `update_in` closure so re-entrant GPUI tasks that
    /// the OLE message pump dispatches cannot find `App` already borrowed.
    pub(super) fn begin_drag_out(
        &mut self,
        drag: &FileDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !drag_out::supported()
            || !drag.remote
            || drag.paths.is_empty()
            || self.drag_out.is_some()
        {
            return;
        }
        let Some(service) = self.files_service() else {
            return;
        };
        let Some(remote) = service.remote().cloned() else {
            return;
        };
        let staging = drag_out::new_staging_dir();
        if std::fs::create_dir_all(&staging).is_err() {
            return;
        }
        let label = drag.label.clone();
        let id = self
            .transfers
            .start(TransferDirection::Download, label, None);
        let Some(cancel) = self
            .transfers
            .jobs()
            .iter()
            .find(|job| job.id == id)
            .map(TransferJob::cancel_flag)
        else {
            return;
        };
        self.drag_out = Some(DragOutJob {
            staging: staging.clone(),
            cancel: cancel.clone(),
            transfer: id,
        });
        let paths: Vec<String> = drag.paths.iter().cloned().collect();

        cx.spawn_in(window, async move |this, cx| {
            let (tx, rx) = async_channel::unbounded::<StageMessage>();
            let worker_cancel = cancel.clone();
            let worker_remote = remote.clone();
            let worker_staging = staging.clone();
            runtime::runtime().spawn(async move {
                // Releasing the button or pressing Escape cancels staging the
                // same way the native drag loop would. A small poller watches
                // the gesture so directory walks (which report no bytes) stop
                // promptly; the engine itself only observes the cancel flag.
                let gesture_cancel = worker_cancel.clone();
                let gesture_watch = tokio::spawn(async move {
                    while !gesture_cancel.load(Ordering::Relaxed) {
                        let button = drag_out::left_button_down();
                        let escape = drag_out::escape_down();
                        if !button || escape {
                            gesture_cancel.store(true, Ordering::Relaxed);
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                });
                let mut last_sent = 0u64;
                let mut progress = |done: u64| {
                    if done.saturating_sub(last_sent) >= PROGRESS_STEP {
                        last_sent = done;
                        let _ = tx.try_send(StageMessage::Progress(done));
                    }
                };
                let total = remote_total(&worker_remote, &paths, &worker_cancel).await;
                if let Ok(total) = total {
                    let _ = tx.send(StageMessage::Total(total)).await;
                }
                let result = stage_paths(
                    &worker_remote,
                    &paths,
                    &worker_staging,
                    &worker_cancel,
                    &mut progress,
                )
                .await;
                gesture_watch.abort();
                let _ = tx.send(StageMessage::Done(result)).await;
            });

            while let Ok(message) = rx.recv().await {
                match message {
                    StageMessage::Total(total) => {
                        let _ = this.update(cx, |this, cx| {
                            this.transfers.progress(id, 0, Some(total));
                            cx.notify();
                        });
                    }
                    StageMessage::Progress(done) => {
                        let _ = this.update(cx, |this, cx| {
                            this.transfers.progress(id, done, None);
                            cx.notify();
                        });
                    }
                    StageMessage::Done(result) => {
                        let top_level = match result {
                            Ok(paths) => paths,
                            Err(error) => {
                                let _ = this.update_in(cx, |this, _window, cx| {
                                    match error {
                                        // The user came back (or released)
                                        // before anything reached the OS, so
                                        // there is no transfer to report.
                                        StageError::Cancelled => {
                                            this.transfers.remove(id);
                                        }
                                        StageError::Message(message) => {
                                            this.transfers
                                                .finish(id, TransferState::Failed(message));
                                        }
                                    }
                                    if this.drag_out.as_ref().is_some_and(|job| job.transfer == id)
                                    {
                                        this.drag_out = None;
                                    }
                                    cx.notify();
                                });
                                drag_out::discard(&staging);
                                return;
                            }
                        };
                        // The pointer may have come back into the window
                        // while the download ran (the user changed their mind
                        // and wants to drop on a pane). Only start the native
                        // drag while it is still outside.
                        let outside = this
                            .update_in(cx, |_this, window, cx| {
                                let position = window.mouse_position();
                                let size = window.bounds().size;
                                let outside = position.x < px(0.0)
                                    || position.y < px(0.0)
                                    || position.x > size.width
                                    || position.y > size.height;
                                if outside {
                                    // The internal drag must end before the
                                    // OS takes over.
                                    cx.stop_active_drag(window);
                                }
                                outside
                            })
                            .unwrap_or(false);
                        let button = drag_out::left_button_down();
                        let escape = drag_out::escape_down();
                        if cancel.load(Ordering::Relaxed) || !outside || !button || escape {
                            let _ = this.update_in(cx, |this, _window, cx| {
                                this.transfers.remove(id);
                                if this.drag_out.as_ref().is_some_and(|job| job.transfer == id) {
                                    this.drag_out = None;
                                }
                                cx.notify();
                            });
                            drag_out::discard(&staging);
                            return;
                        }
                        // Blocks in the OLE drag loop; no `App` borrow is held.
                        let outcome = drag_out::drag_files(&top_level);
                        let _ = this.update_in(cx, |this, _window, cx| {
                            match &outcome {
                                DragOutcome::Dropped => {
                                    this.transfers.finish(id, TransferState::Finished);
                                }
                                // Dropping on nothing discards the staged copy;
                                // leave no progress row for an abandoned drag.
                                DragOutcome::Cancelled => {
                                    this.transfers.remove(id);
                                }
                                DragOutcome::Failed(message) => {
                                    this.transfers
                                        .finish(id, TransferState::Failed(message.clone()));
                                }
                            }
                            if this.drag_out.as_ref().is_some_and(|job| job.transfer == id) {
                                this.drag_out = None;
                            }
                            cx.notify();
                        });
                        match outcome {
                            DragOutcome::Dropped => {
                                // Explorer may still be copying; remove the
                                // staging directory later.
                                let staging = staging.clone();
                                runtime::runtime().spawn(async move {
                                    tokio::time::sleep(drag_out::KEEP_AFTER_DROP).await;
                                    drag_out::discard(&staging);
                                });
                            }
                            _ => drag_out::discard(&staging),
                        }
                        return;
                    }
                }
            }
        })
        .detach();
    }
}

enum StageMessage {
    Total(u64),
    Progress(u64),
    Done(Result<Vec<PathBuf>, StageError>),
}

/// Total bytes of the dragged remote entries, for the progress row.
async fn remote_total(remote: &RemoteFs, paths: &[String], cancel: &AtomicBool) -> Result<u64, ()> {
    let mut total = 0u64;
    for path in paths {
        total = total.saturating_add(remote_total_path(remote, path, cancel).await?);
    }
    Ok(total)
}

async fn remote_total_path(remote: &RemoteFs, path: &str, cancel: &AtomicBool) -> Result<u64, ()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(());
    }
    let stat = remote.stat(path).await.map_err(|_| ())?;
    match stat.kind {
        cob_remote::RemoteKind::File => Ok(stat.size.unwrap_or(0)),
        cob_remote::RemoteKind::Dir => {
            let mut total = 0u64;
            for entry in remote.list_all(path).await.map_err(|_| ())? {
                total = total.saturating_add(
                    Box::pin(remote_total_path(remote, &entry.path, cancel)).await?,
                );
            }
            Ok(total)
        }
        _ => Ok(0),
    }
}

/// Result of one uploaded item or directory.
struct UploadSummary {
    failed: Vec<String>,
}

#[derive(Debug)]
enum UploadError {
    Cancelled,
    Message(String),
}

fn io_message(error: std::io::Error) -> String {
    error.to_string()
}

/// A directory with thousands of failing files must not grow the job's error
/// list without bound; the UI only shows a handful anyway.
const MAX_RECORDED_FAILURES: usize = 64;

fn record_failure(summary: &mut UploadSummary, message: String) {
    if summary.failed.len() < MAX_RECORDED_FAILURES {
        summary.failed.push(message);
    }
}

/// Upload one local file or directory tree. A failed child is recorded and the
/// walk continues; cancellation stops the whole job.
async fn upload_tree(
    remote: &RemoteFs,
    source: &Path,
    destination: &str,
    policy: UploadPolicy,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(u64) + Send),
) -> Result<UploadSummary, UploadError> {
    let mut summary = UploadSummary { failed: Vec::new() };
    let metadata = std::fs::symlink_metadata(source).map_err(|error| {
        UploadError::Message(format!("{}: {}", source.display(), io_message(error)))
    })?;
    if metadata.file_type().is_symlink() {
        record_failure(
            &mut summary,
            format!("{}: symbolic links are not uploaded", source.display()),
        );
        return Ok(summary);
    }
    if metadata.is_dir() {
        let exists = remote
            .exists(destination)
            .await
            .map_err(|error| UploadError::Message(format!("{destination}: {error}")))?;
        if exists {
            // "Skip existing" leaves an existing folder and everything under
            // it untouched; otherwise the upload merges into it.
            if !policy.replaces() {
                return Ok(summary);
            }
            let stat = remote
                .stat(destination)
                .await
                .map_err(|error| UploadError::Message(format!("{destination}: {error}")))?;
            if stat.kind != cob_remote::RemoteKind::Dir {
                record_failure(
                    &mut summary,
                    format!("{destination}: a file already exists where the folder should go"),
                );
                return Ok(summary);
            }
        } else {
            remote
                .create_dir(destination)
                .await
                .map_err(|error| UploadError::Message(format!("{destination}: {error}")))?;
        }
        for child in sorted_children(source) {
            if cancel.load(Ordering::Relaxed) {
                return Err(UploadError::Cancelled);
            }
            let Some(name) = source_name(&child) else {
                continue;
            };
            let child_destination = join_remote(destination, &name);
            match Box::pin(upload_tree(
                remote,
                &child,
                &child_destination,
                policy,
                cancel,
                progress,
            ))
            .await
            {
                Ok(child_summary) => {
                    for failure in child_summary.failed {
                        record_failure(&mut summary, failure);
                    }
                }
                Err(UploadError::Cancelled) => return Err(UploadError::Cancelled),
                Err(UploadError::Message(message)) => record_failure(&mut summary, message),
            }
        }
        return Ok(summary);
    }

    let exists = remote
        .exists(destination)
        .await
        .map_err(|error| UploadError::Message(format!("{destination}: {error}")))?;
    if exists {
        if !policy.replaces() {
            return Ok(summary);
        }
        let stat = remote
            .stat(destination)
            .await
            .map_err(|error| UploadError::Message(format!("{destination}: {error}")))?;
        if stat.kind == cob_remote::RemoteKind::Dir {
            record_failure(
                &mut summary,
                format!("{destination}: a folder already exists where the file should go"),
            );
            return Ok(summary);
        }
    }
    remote
        .upload_stream(source, destination, cancel, progress)
        .await
        .map_err(|error| match error {
            cob_remote::RemoteFsError::Cancelled => UploadError::Cancelled,
            other => UploadError::Message(format!("{destination}: {other}")),
        })?;
    Ok(summary)
}

/// Why staging stopped. Cancellation is not an error banner.
#[derive(Debug)]
enum StageError {
    Cancelled,
    Message(String),
}

fn stage_message(error: StageError, context: &str) -> StageError {
    match error {
        StageError::Cancelled => StageError::Cancelled,
        StageError::Message(message) => StageError::Message(format!("{context}: {message}")),
    }
}

fn download_error(error: cob_remote::RemoteFsError, context: &str) -> StageError {
    match error {
        cob_remote::RemoteFsError::Cancelled => StageError::Cancelled,
        other => StageError::Message(format!("{context}: {other}")),
    }
}

/// Download every dragged remote entry into `staging`, one subdirectory per
/// dragged item so equal file names from different folders cannot collide.
/// Returns the staged top-level paths for the native drag.
async fn stage_paths(
    remote: &RemoteFs,
    paths: &[String],
    staging: &Path,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(u64) + Send),
) -> Result<Vec<PathBuf>, StageError> {
    let mut top_level = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(StageError::Cancelled);
        }
        let name = last_segment(path);
        let directory = staging.join(index.to_string());
        std::fs::create_dir_all(&directory)
            .map_err(|error| StageError::Message(error.to_string()))?;
        let target = directory.join(name);
        let stat = remote
            .stat(path)
            .await
            .map_err(|error| download_error(error, path))?;
        match stat.kind {
            cob_remote::RemoteKind::File => {
                remote
                    .download_stream(path, &target, cancel, progress)
                    .await
                    .map_err(|error| download_error(error, path))?;
            }
            cob_remote::RemoteKind::Dir => {
                stage_remote_dir(remote, path, &target, cancel, progress)
                    .await
                    .map_err(|error| stage_message(error, path))?;
            }
            _ => {
                return Err(StageError::Message(format!(
                    "{path}: symbolic links are not downloaded"
                )));
            }
        }
        top_level.push(target);
    }
    Ok(top_level)
}

async fn stage_remote_dir(
    remote: &RemoteFs,
    path: &str,
    target: &Path,
    cancel: &AtomicBool,
    progress: &mut (dyn FnMut(u64) + Send),
) -> Result<(), StageError> {
    std::fs::create_dir_all(target).map_err(|error| StageError::Message(error.to_string()))?;
    for entry in remote
        .list_all(path)
        .await
        .map_err(|error| download_error(error, path))?
    {
        if cancel.load(Ordering::Relaxed) {
            return Err(StageError::Cancelled);
        }
        let child = target.join(&entry.name);
        match entry.kind {
            cob_remote::RemoteKind::File => {
                remote
                    .download_stream(&entry.path, &child, cancel, progress)
                    .await
                    .map_err(|error| download_error(error, &entry.path))?;
            }
            cob_remote::RemoteKind::Dir => {
                Box::pin(stage_remote_dir(
                    remote,
                    &entry.path,
                    &child,
                    cancel,
                    progress,
                ))
                .await?;
            }
            _ => {
                // Symlinks are skipped rather than followed, matching the
                // file-copy rules.
            }
        }
    }
    Ok(())
}

/// Opt-in verification of the S7 transfer engine against a real host. The GUI
/// glue (drop targeting, dialogs) is exercised in a real window; this covers
/// the recursive upload, skip/overwrite policy, staging download and cancel.
///
/// ```text
/// COBDECK_TEST_SSH_HOST=example COBDECK_TEST_SSH_USER=me \
/// COBDECK_TEST_SSH_PASSWORD=... COBDECK_TEST_SSH_PORT=22 \
/// cargo test -p cobdeck transfers::remote_e2e -- --ignored --nocapture
/// ```
#[cfg(test)]
mod remote_e2e {
    use super::*;

    fn config() -> Option<cob_ssh::SshConfig> {
        let host = std::env::var("COBDECK_TEST_SSH_HOST").ok()?;
        let user = std::env::var("COBDECK_TEST_SSH_USER").ok()?;
        let password = std::env::var("COBDECK_TEST_SSH_PASSWORD").ok()?;
        let port = std::env::var("COBDECK_TEST_SSH_PORT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(22);
        let known_hosts =
            std::env::temp_dir().join(format!("{}-s7-e2e-known-hosts", cob_brand::SLUG));
        Some(cob_ssh::SshConfig {
            host,
            port,
            user,
            auth: cob_ssh::SshAuth::Password(password.into()),
            cols: 100,
            rows: 30,
            scrollback: 1_000,
            accept_unknown_host_key: true,
            known_hosts_path: Some(known_hosts),
            known_hosts_fallback_path: None,
        })
    }

    #[test]
    #[ignore = "requires COBDECK_TEST_SSH_* and a disposable host"]
    fn recursive_upload_and_staging_round_trip_on_a_real_host() {
        let Some(config) = config() else {
            eprintln!("skipped: COBDECK_TEST_SSH_* is not set");
            return;
        };
        runtime::runtime().block_on(async move {
            let session = cob_ssh::connect_session(config).await.expect("ssh connect");
            let control = session.control.clone();
            let root = format!(
                "/tmp/{}-s7-e2e-{}-{}",
                cob_brand::SLUG,
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock")
                    .as_nanos()
            );
            exec(&control, &format!("mkdir -p {root}")).await;
            let remote = RemoteFs::connect(control.clone(), root.clone())
                .await
                .expect("remote fs");

            let local = std::env::temp_dir().join(format!(
                "{}-s7-e2e-local-{}",
                cob_brand::SLUG,
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&local);
            std::fs::create_dir_all(local.join("sub")).unwrap();
            std::fs::write(local.join("a.txt"), "alpha\n").unwrap();
            std::fs::write(local.join("sub/b.txt"), "beta\n").unwrap();

            let cancel = AtomicBool::new(false);
            let mut progress = |_done: u64| {};
            let uploaded = upload_tree(
                &remote,
                &local,
                "tree",
                UploadPolicy::Overwrite,
                &cancel,
                &mut progress,
            )
            .await
            .expect("recursive upload");
            assert!(uploaded.failed.is_empty(), "{:?}", uploaded.failed);
            assert_eq!(
                remote.read_file("tree/a.txt").await.unwrap().text,
                "alpha\n"
            );
            assert_eq!(
                remote.read_file("tree/sub/b.txt").await.unwrap().text,
                "beta\n"
            );

            // Skip leaves the existing tree alone; overwrite replaces it.
            std::fs::write(local.join("a.txt"), "changed\n").unwrap();
            let skipped = upload_tree(
                &remote,
                &local,
                "tree",
                UploadPolicy::Skip,
                &cancel,
                &mut progress,
            )
            .await
            .expect("skipped upload");
            assert!(skipped.failed.is_empty());
            assert_eq!(
                remote.read_file("tree/a.txt").await.unwrap().text,
                "alpha\n"
            );
            upload_tree(
                &remote,
                &local,
                "tree",
                UploadPolicy::Overwrite,
                &cancel,
                &mut progress,
            )
            .await
            .expect("overwriting upload");
            assert_eq!(
                remote.read_file("tree/a.txt").await.unwrap().text,
                "changed\n"
            );

            // Staging downloads both a file and a directory for a drag-out.
            let staging = std::env::temp_dir().join(format!(
                "{}-s7-e2e-staging-{}",
                cob_brand::SLUG,
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&staging);
            std::fs::create_dir_all(&staging).unwrap();
            let paths = vec!["tree/a.txt".to_string(), "tree/sub".to_string()];
            let top = stage_paths(&remote, &paths, &staging, &cancel, &mut progress)
                .await
                .expect("staging download");
            assert_eq!(top.len(), 2);
            assert_eq!(std::fs::read_to_string(&top[0]).unwrap(), "changed\n");
            assert_eq!(
                std::fs::read_to_string(top[1].join("b.txt")).unwrap(),
                "beta\n"
            );

            // Cancellation is reported as cancellation, not as an error.
            let cancelled = AtomicBool::new(true);
            assert!(matches!(
                stage_paths(&remote, &paths[..1], &staging, &cancelled, &mut progress).await,
                Err(StageError::Cancelled)
            ));

            let _ = remote.delete("tree", true).await;
            exec(&control, &format!("rm -rf {root}")).await;
            let _ = std::fs::remove_dir_all(&local);
            let _ = std::fs::remove_dir_all(&staging);
            session.control.shutdown().await;
        });
    }

    async fn exec(control: &cob_ssh::SshControl, command: &str) {
        let output = control
            .exec(command, Duration::from_secs(15), 64 * 1024)
            .await
            .expect("remote exec");
        assert!(
            !output.timed_out && !output.rejected,
            "remote command failed: {command}"
        );
    }
}
