//! Change detection for open remote editors.
//!
//! A local workspace learns about external writes from `notify`; SFTP has no
//! watcher, so the only portable answer is to ask the server. This window-level
//! loop polls the open remote tabs while the window is active, and an editor
//! tab switch or window activation checks the active tab immediately. A clean
//! buffer reloads in place (the caret is kept); a dirty one raises the same
//! Reload/Keep/Overwrite banner a local tab gets. Tabs whose metadata did not
//! move are not read, so a poll costs one `stat` round trip per open tab.
//!
//! A server-side watcher (`inotifywait`/`fswatch`, or a small remote agent like
//! VS Code Server) is the planned replacement for this polling; see
//! `docs/VSCODE-PARITY-TODO.md`.

use std::time::Duration;

use cob_remote::{RemoteFs, RemoteFsError, RemoteKind};

use super::*;
use crate::fs_service::{ServiceFile, content_from_remote};

/// Cadence while the window is active.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Cadence while the window is in the background. Returning focus to the window
/// triggers an immediate check of the active tab, so this only keeps the other
/// open tabs roughly in sync.
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(10);

struct RemoteCandidate {
    id: u64,
    path: String,
    etag: String,
    mtime: u64,
    size: u64,
    remote: RemoteFs,
}

enum RemoteOutcome {
    Missing,
    Unchanged,
    Changed(ServiceFile),
    Failed,
}

struct RemoteCheck {
    id: u64,
    path: String,
    etag: String,
    outcome: RemoteOutcome,
}

impl CobDeckApp {
    /// Start this window's remote-editor watcher. Idle (no SFTP traffic) while
    /// the window has no open remote tabs.
    pub(in crate::app) fn start_remote_editor_watch(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remote_editor_window_active = window.is_window_active();
        if self.remote_editor_activation.is_none() {
            self.remote_editor_activation =
                Some(cx.observe_window_activation(window, |this, window, cx| {
                    let active = window.is_window_active();
                    this.remote_editor_window_active = active;
                    if active {
                        this.remote_editor_check_now(cx);
                    }
                }));
        }
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(active) = this.update(cx, |this, _cx| this.remote_editor_window_active)
                else {
                    return;
                };
                cx.background_executor()
                    .timer(if active {
                        POLL_INTERVAL
                    } else {
                        IDLE_POLL_INTERVAL
                    })
                    .await;
                let Ok(active) = this.update(cx, |this, _cx| this.remote_editor_window_active)
                else {
                    return;
                };
                if !active {
                    continue;
                }
                let Ok(candidates) = this.update(cx, |this, _cx| this.remote_editor_candidates())
                else {
                    return;
                };
                if candidates.is_empty() {
                    continue;
                }
                // SFTP belongs on the Tokio runtime; the GPUI executor has no
                // reactor. Results come back through the channel.
                let checks = start_remote_check(candidates);
                let Ok(checks) = checks.recv().await else {
                    continue;
                };
                if this
                    .update(cx, |this, cx| this.apply_remote_editor_checks(checks, cx))
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
    }

    /// Check the active tab now: window activation and an editor-tab switch
    /// use this so the visible file does not wait for the periodic poll.
    pub(super) fn remote_editor_check_now(&mut self, cx: &mut Context<Self>) {
        let Some(candidate) = self.remote_editor_active_candidate() else {
            return;
        };
        let checks = start_remote_check(vec![candidate]);
        cx.spawn(async move |this, cx| {
            let Ok(checks) = checks.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.apply_remote_editor_checks(checks, cx));
        })
        .detach();
    }

    fn remote_editor_candidates(&self) -> Vec<RemoteCandidate> {
        self.editors
            .iter()
            .filter_map(|editor| self.remote_editor_candidate(editor))
            .collect()
    }

    fn remote_editor_active_candidate(&self) -> Option<RemoteCandidate> {
        self.active_file()
            .and_then(|editor| self.remote_editor_candidate(editor))
    }

    fn remote_editor_candidate(&self, editor: &OpenFile) -> Option<RemoteCandidate> {
        if editor.remote.is_none()
            || editor.diff.is_some()
            || editor.binary
            || editor.truncated
            || editor.read_only
            || editor.saving
            || editor.conflict.is_some()
        {
            return None;
        }
        Some(RemoteCandidate {
            id: editor.id,
            path: editor.path.clone(),
            etag: editor.etag.clone(),
            mtime: editor.mtime,
            size: editor.size,
            remote: editor.remote.clone()?,
        })
    }

    fn apply_remote_editor_checks(&mut self, checks: Vec<RemoteCheck>, cx: &mut Context<Self>) {
        let mut reloaded = false;
        let mut changed = false;
        for check in checks {
            let Some(editor) = self
                .editors
                .iter_mut()
                .find(|editor| editor.id == check.id && editor.path == check.path)
            else {
                continue;
            };
            // A save or reload while the worker ran makes this answer describe
            // a file state the tab no longer has.
            if editor.etag != check.etag {
                continue;
            }
            match check.outcome {
                // A transient network or permission failure must not mark the
                // buffer orphaned; the next poll will ask again.
                RemoteOutcome::Failed => {}
                RemoteOutcome::Missing => {
                    // A two-second sample can land in the gap of a save that
                    // unlinks and recreates the target, so a remote tab is
                    // never closed here. The banner keeps the buffer; a later
                    // poll clears it when the file reappears.
                    if !editor.orphan {
                        editor.orphan = true;
                        editor.external_change = Some(ExternalChange {
                            mtime: 0,
                            size: 0,
                            deleted: true,
                        });
                        changed = true;
                    }
                }
                RemoteOutcome::Unchanged => {
                    if editor.orphan {
                        // The file came back at the state the buffer was based
                        // on; the deletion banner has nothing left to report.
                        editor.orphan = false;
                        editor.external_change = None;
                        changed = true;
                    } else if !editor.dirty() && editor.external_change.is_some() {
                        // A clean tab clears a stale banner. A dirty tab keeps
                        // one whose reported metadata still matches (the
                        // banner path remembers that metadata), so an agent's
                        // edit is not silently dismissed.
                        editor.external_change = None;
                        changed = true;
                    }
                }
                RemoteOutcome::Changed(service) => {
                    let ServiceFile { mut content, .. } = service;
                    if content.etag == editor.etag {
                        // The file moved back to the state the buffer was
                        // based on (for example an agent reverted its edit):
                        // there is no longer an external change to report.
                        if editor.external_change.is_some() || editor.orphan {
                            editor.external_change = None;
                            editor.orphan = false;
                            changed = true;
                        }
                    } else if content.text == editor.text {
                        // The metadata moved but the bytes did not (a `touch`,
                        // or a save that raced us). Keep the buffer and its
                        // undo/folds; only refresh the write precondition.
                        let text = std::mem::take(&mut content.text);
                        if editor.dirty() {
                            editor.set_original(text);
                        }
                        editor.etag = content.etag;
                        editor.mtime = content.mtime;
                        editor.size = content.size;
                        editor.encoding = content.encoding;
                        editor.eol = content.eol;
                        editor.truncated = content.truncated;
                        editor.read_only = content.truncated;
                        editor.external_change = None;
                        editor.orphan = false;
                        changed = true;
                    } else if editor.dirty() {
                        let next = ExternalChange {
                            mtime: content.mtime,
                            size: content.size,
                            deleted: false,
                        };
                        // The path exists again (it may have briefly looked
                        // deleted); only the content banner applies now.
                        if editor.orphan {
                            editor.orphan = false;
                            changed = true;
                        }
                        // Remember the reported state even while the banner
                        // stays up: the next poll then sees matching metadata
                        // and does not re-read the file every two seconds.
                        editor.mtime = next.mtime;
                        editor.size = next.size;
                        if editor.external_change.as_ref() != Some(&next) {
                            editor.external_change = Some(next);
                            changed = true;
                        }
                    } else {
                        let cursor = editor.cursor;
                        let preview = editor.tab_preview;
                        let markdown_preview = editor.preview;
                        let remote = editor.remote.clone();
                        let mut file = OpenFile::from_service(
                            ServiceFile {
                                content,
                                remote_bytes: None,
                            },
                            remote,
                        );
                        file.cursor = editor_floor_char_boundary(&file.text, cursor);
                        file.tab_preview = preview;
                        file.preview = markdown_preview;
                        *editor = file;
                        reloaded = true;
                    }
                }
            }
        }
        if reloaded {
            // The replacement is a fresh `OpenFile`; drop both projections so
            // the next frame rebuilds them from the new text.
            *self.editor_lines_cache.borrow_mut() = None;
            *self.editor_folds_cache.borrow_mut() = None;
        }
        if changed || reloaded {
            // The GIT panel and Quick Diff marks read the same work tree; keep
            // them in step with the editor that just changed.
            cx.notify();
            self.schedule_git_refresh(cx);
        }
    }
}

fn start_remote_check(
    candidates: Vec<RemoteCandidate>,
) -> async_channel::Receiver<Vec<RemoteCheck>> {
    let (tx, rx) = async_channel::bounded(1);
    // SFTP belongs on the Tokio runtime; the GPUI executor has no reactor.
    crate::runtime::runtime().spawn(async move {
        let mut checks = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            checks.push(check_remote_candidate(candidate).await);
        }
        let _ = tx.send(checks).await;
    });
    rx
}

async fn check_remote_candidate(candidate: RemoteCandidate) -> RemoteCheck {
    let outcome = remote_outcome(&candidate).await;
    RemoteCheck {
        id: candidate.id,
        path: candidate.path,
        etag: candidate.etag,
        outcome,
    }
}

async fn remote_outcome(candidate: &RemoteCandidate) -> RemoteOutcome {
    // `resolve_read` collapses every SFTP failure to `NotFound`; a dropped
    // connection must not look like a deleted file.
    if !candidate.remote.control().is_connected().await {
        return RemoteOutcome::Failed;
    }
    // One `stat` per poll; only a moved size/mtime pays for the full read.
    match candidate.remote.stat(&candidate.path).await {
        Ok(stat) => {
            if stat.kind != RemoteKind::File {
                return RemoteOutcome::Missing;
            }
            if stat.size == Some(candidate.size) && stat.mtime == Some(candidate.mtime) {
                return RemoteOutcome::Unchanged;
            }
        }
        Err(RemoteFsError::NotFound(_)) => return RemoteOutcome::Missing,
        Err(_) => return RemoteOutcome::Failed,
    }
    match candidate.remote.read_file(&candidate.path).await {
        Ok(file) => {
            let content = content_from_remote(candidate.remote.root(), file);
            RemoteOutcome::Changed(ServiceFile {
                content,
                remote_bytes: None,
            })
        }
        Err(RemoteFsError::NotFound(_) | RemoteFsError::IsDirectory(_)) => RemoteOutcome::Missing,
        Err(_) => RemoteOutcome::Failed,
    }
}
