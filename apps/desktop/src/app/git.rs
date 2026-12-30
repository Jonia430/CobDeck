//! Workspace Git status, history, file badges, staging and commits.

use super::{DeckApp, PaneItem, Space};
use crate::backend::{Backend, FsReply};
use crate::diff_pane::DiffPane;
use crate::file_ops::base_name;
use crate::i18n::{tr, tr_args};
use crate::server_git::{commits_from_protocol, status_from_protocol};
use crate::tool_panel::{FilesGitData, FilesGitFile, GitToolCommit, GitToolData, GitToolFile};
use cob_fs::FsError;
use cob_git::{CommitOptions, GitCommit, GitStatus};
use cob_server_protocol::{GitLogResult, GitStatusResult};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::label::Label;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::collections::HashSet;
use std::sync::Arc;

const GIT_LOG_LIMIT: usize = 50;

struct GitFileRow {
    path: String,
    code: char,
    /// The compact FILES marker (`M`, `A`, `U`, ...), matching 0.1.
    label: char,
    orig_path: Option<String>,
    /// The row belongs to the staged section (`git diff --cached`) rather than
    /// the working-tree section.
    staged: bool,
}

pub(super) struct GitInfo {
    pub(super) repo: bool,
    pub(super) branch: SharedString,
    /// Count paths before a partially staged file expands into two rows.
    pub(super) changed_files: usize,
    pub(super) upstream: Option<String>,
    operation: String,
    ahead: u32,
    behind: u32,
    commits: Vec<GitCommit>,
    more_history: bool,
    loading_history: bool,
    files: Vec<GitFileRow>,
    /// Paths Git reports as ignored. Directories keep Git's trailing slash.
    ignored: Vec<String>,
    error: Option<SharedString>,
}

impl Default for GitInfo {
    fn default() -> Self {
        Self {
            repo: false,
            branch: "—".into(),
            changed_files: 0,
            upstream: None,
            operation: String::new(),
            ahead: 0,
            behind: 0,
            commits: Vec::new(),
            more_history: false,
            loading_history: false,
            files: Vec::new(),
            ignored: Vec::new(),
            error: None,
        }
    }
}

impl GitInfo {
    /// One mapping for the local and remote status results, so the
    /// GIT panel is identical on both backends.
    fn from_status(status: GitStatus, commits: Vec<GitCommit>) -> Self {
        Self {
            repo: true,
            changed_files: status.files.len(),
            upstream: status.upstream.clone(),
            operation: status.operation.label().into(),
            branch: if status.branch.is_empty() {
                "HEAD".into()
            } else {
                status.branch.clone().into()
            },
            ahead: status.ahead,
            behind: status.behind,
            more_history: commits.len() > GIT_LOG_LIMIT,
            loading_history: false,
            commits: commits.into_iter().take(GIT_LOG_LIMIT).collect(),
            files: status
                .files
                .iter()
                .flat_map(|file| {
                    let conflict = file.kind == "conflict";
                    // A file with changes on both sides appears in both
                    // sections, exactly as the staged and working-tree diffs
                    // are two separate views of it.
                    let staged = file.staged.then(|| GitFileRow {
                        path: file.path.clone(),
                        code: if conflict { '!' } else { file.index },
                        label: file.label.chars().next().unwrap_or('M'),
                        orig_path: file.orig_path.clone(),
                        staged: true,
                    });
                    let unstaged = file.unstaged.then(|| GitFileRow {
                        path: file.path.clone(),
                        code: if conflict { '!' } else { file.worktree },
                        label: file.label.chars().next().unwrap_or('M'),
                        orig_path: file.orig_path.clone(),
                        staged: false,
                    });
                    staged.into_iter().chain(unstaged)
                })
                .collect(),
            ignored: status.ignored,
            error: None,
        }
    }
}

/// Build the GIT panel model from the two `cobdeck-server` queries.
///
/// A non-repository workspace clears the panel like the remote "not a git
/// repository" path, while a protocol failure keeps the panel visible and
/// surfaces the error message. The status conversion itself lives in
/// `server_git` so server and local panels share one model.
fn server_git_info(
    status: Result<GitStatusResult, FsError>,
    log: Result<GitLogResult, FsError>,
) -> GitInfo {
    let status = match status {
        Ok(status) => status,
        Err(error) => {
            let message = error.to_string();
            if message
                .to_ascii_lowercase()
                .contains("not a git repository")
            {
                return GitInfo::default();
            }
            log::warn!("1.0 server git: status failed: {message}");
            return GitInfo {
                repo: true,
                error: Some(message.into()),
                ..GitInfo::default()
            };
        }
    };
    if !status.is_repo {
        return GitInfo::default();
    }
    let status_error = status.error.clone();
    let commits = match log {
        Ok(log) => commits_from_protocol(log),
        Err(error) => {
            log::warn!("1.0 server git: log failed: {error}");
            Vec::new()
        }
    };
    let mut git = GitInfo::from_status(status_from_protocol(status), commits);
    if let Some(error) = status_error {
        git.error = Some(error.into());
    }
    git
}

/// Expand one section's requested paths with their rename source, so staging,
/// unstaging and discarding a renamed file act on both sides of the entry.
fn expand_git_section_paths(files: &[GitFileRow], paths: &[String], staged: bool) -> Vec<String> {
    let mut expanded = Vec::new();
    let mut seen = HashSet::new();
    for path in paths {
        if !seen.insert(path.clone()) {
            continue;
        }
        expanded.push(path.clone());
        if let Some(file) = files
            .iter()
            .find(|file| file.staged == staged && &file.path == path)
            && let Some(orig) = &file.orig_path
            && orig != path
            && seen.insert(orig.clone())
        {
            expanded.push(orig.clone());
        }
    }
    expanded
}

/// Paths for the local and server discard backends: every target plus its
/// rename source, deduplicated across the selection.
fn git_discard_paths(targets: &[(String, Option<String>, char)]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for (path, orig, code) in targets {
        if seen.insert(path.clone()) {
            paths.push(path.clone());
        }
        if *code == 'R'
            && let Some(orig) = orig.as_ref().filter(|orig| *orig != path)
            && seen.insert(orig.clone())
        {
            paths.push(orig.clone());
        }
    }
    paths
}
impl GitInfo {
    pub(super) fn file_badges(&self) -> FilesGitData {
        FilesGitData {
            repository: self.repo,
            files: self
                .files
                .iter()
                .map(|file| FilesGitFile {
                    path: file.path.clone(),
                    label: file.label,
                })
                .collect(),
            ignored: self.ignored.clone(),
        }
    }
}

impl DeckApp {
    /// Reload only the status the GIT panel shows. Diff panes that emitted a
    /// change already reloaded themselves.
    pub(super) fn reload_git_info(&mut self, cx: &mut Context<Self>) {
        self.load_git_info(false, cx);
    }
    pub(super) fn refresh_git_async(&mut self, cx: &mut Context<Self>) {
        if self.tool_visible {
            self.load_git_info(true, cx);
        }
    }

    pub(crate) fn load_more_history(&mut self, cx: &mut Context<Self>) {
        let ws_id = self.host.active_ws.clone();
        let Some(space) = self.host.spaces.get_mut(&ws_id) else {
            return;
        };
        let Some(backend) = space.backend().cloned() else {
            return;
        };
        let git = &mut space.git;
        if !git.more_history || git.loading_history {
            return;
        }
        let count = git.commits.len();
        // Repeat the boundary commit to detect a moving HEAD or an older server ignoring offset.
        let log = backend.git_log(GIT_LOG_LIMIT as u32 + 2, (count - 1) as u32);
        git.loading_history = true;
        self.refresh_tool_panels(cx);
        cx.spawn(async move |this, cx| {
            let result = log.resolve().await;
            let _ = this.update(cx, |this, cx| {
                let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                    return;
                };
                let git = &mut space.git;
                if !git.loading_history || git.commits.len() != count {
                    return;
                }
                git.loading_history = false;
                match result {
                    Ok(log) => {
                        let page = commits_from_protocol(log);
                        if page.first().map(|c| &c.hash) == git.commits.last().map(|c| &c.hash) {
                            git.more_history = page.len() > GIT_LOG_LIMIT + 1;
                            git.commits
                                .extend(page.into_iter().skip(1).take(GIT_LOG_LIMIT));
                        } else {
                            git.error = Some(
                                tr("提交历史已变化或服务端不支持分页，请刷新或升级服务端").into(),
                            );
                        }
                    }
                    Err(error) => git.error = Some(error.to_string().into()),
                }
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Both hosts deliver typed status and log results off the UI thread.
    fn load_git_info(&mut self, require_visible: bool, cx: &mut Context<Self>) {
        let Some(backend) = self.current_space().and_then(Space::backend).cloned() else {
            return;
        };
        let ws_id = self.host.active_ws.clone();
        let host_generation = self.host_generation;
        self.git_generation = self.git_generation.wrapping_add(1);
        let generation = self.git_generation;
        let status = backend.git_status();
        let log = backend.git_log(GIT_LOG_LIMIT as u32 + 1, 0);
        cx.spawn(async move |this, cx| {
            let status = status.resolve().await;
            let log = log.resolve().await;
            let _ = this.update(cx, |this, cx| {
                if (require_visible && !this.tool_visible)
                    || this.host_generation != host_generation
                    || this.host.active_ws != ws_id
                    || this.git_generation != generation
                {
                    return;
                }
                let Some(space) = this.host.spaces.get_mut(&ws_id) else {
                    return;
                };
                let mut git = server_git_info(status, log);
                if git.more_history
                    && space.git.commits.len() > git.commits.len()
                    && git
                        .commits
                        .iter()
                        .zip(&space.git.commits)
                        .all(|(a, b)| a.hash == b.hash)
                {
                    git.commits = std::mem::take(&mut space.git.commits);
                    git.more_history = space.git.more_history;
                }
                space.git = git;
                Self::update_chat_git(space, cx);
                this.refresh_tool_panels(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Reload the status and every open diff in the active workspace. Used
    /// when something outside a diff tab may have changed repository state.
    pub(super) fn refresh_git(&mut self, cx: &mut Context<Self>) {
        self.reload_git_info(cx);
        self.reload_open_diffs(cx);
    }

    fn reload_open_diffs(&mut self, cx: &mut Context<Self>) {
        let diffs: Vec<Entity<DiffPane>> = self
            .current_space()
            .map(|space| {
                space
                    .panes
                    .values()
                    .filter_map(PaneItem::diff)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for diff in diffs {
            diff.update(cx, |pane, cx| pane.load(cx));
        }
    }

    pub(crate) fn stage_all(&mut self, cx: &mut Context<Self>) {
        if let Some(backend) = self.current_space().and_then(Space::backend).cloned() {
            self.spawn_git_op(backend, None, cx, "1.0 git: stage all failed", |backend| {
                backend.git_stage(Vec::new(), true)
            });
        }
    }
    pub(crate) fn unstage_all(&mut self, cx: &mut Context<Self>) {
        if let Some(backend) = self.current_space().and_then(Space::backend).cloned() {
            self.spawn_git_op(
                backend,
                None,
                cx,
                "1.0 git: unstage all failed",
                |backend| backend.git_unstage(Vec::new(), true),
            );
        }
    }
    pub(crate) fn toggle_git_files(
        &mut self,
        ws: &str,
        paths: Vec<String>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host.active_ws != ws {
            return;
        }
        let Some(space) = self.host.spaces.get(ws) else {
            return;
        };
        let paths = expand_git_section_paths(&space.git.files, &paths, staged);
        if paths.is_empty() {
            return;
        }
        if let Some(backend) = self.current_space().and_then(Space::backend).cloned() {
            self.spawn_git_op(
                backend,
                Some(window),
                cx,
                "1.0 git: file stage toggle failed",
                move |backend| {
                    if staged {
                        backend.git_unstage(paths, false)
                    } else {
                        backend.git_stage(paths, false)
                    }
                },
            );
        }
    }
    /// Ask before throwing away working-tree/staged changes. Confirming is
    /// required because a discard cannot be undone.
    pub(crate) fn request_discard_git(
        &mut self,
        ws: &str,
        paths: Vec<String>,
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host.active_ws != ws || paths.is_empty() {
            return;
        }
        if window.has_active_dialog(cx) {
            return;
        }
        let count = paths.len();
        let message = if count == 1 {
            tr_args(
                "丢弃「{name}」的更改？此操作不可撤销。",
                &[("name", base_name(&paths[0]).to_string())],
            )
        } else {
            tr_args(
                "丢弃选中的 {count} 个文件的更改？此操作不可撤销。",
                &[("count", count.to_string())],
            )
        };
        let weak = cx.entity().downgrade();
        let ws = ws.to_string();
        let paths = Arc::new(paths);
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let weak = weak.clone();
            let ws = ws.clone();
            let paths = paths.clone();
            dialog
                .title(tr("丢弃更改"))
                .w(px(480.0))
                .child(Label::new(message.clone()).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-git-discard-cancel")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                }),
                        )
                        .child(
                            Button::new("v1-git-discard-confirm")
                                .danger()
                                .label(tr("丢弃更改"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let weak = weak.clone();
                                    let ws = ws.clone();
                                    let paths = paths.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.discard_git_now(&ws, &paths, staged, window, cx);
                                        });
                                    });
                                }),
                        ),
                )
        });
    }

    fn discard_git_now(
        &mut self,
        ws: &str,
        paths: &[String],
        staged: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host.active_ws != ws {
            return;
        }
        let Some(space) = self.host.spaces.get(ws) else {
            return;
        };
        let requested: HashSet<&str> = paths.iter().map(String::as_str).collect();
        let mut targets = Vec::new();
        let mut seen = HashSet::new();
        for file in &space.git.files {
            if file.staged == staged
                && requested.contains(file.path.as_str())
                && seen.insert(file.path.clone())
            {
                targets.push((file.path.clone(), file.orig_path.clone(), file.code));
            }
        }
        if targets.is_empty() {
            return;
        }
        if let Some(backend) = self.current_space().and_then(Space::backend).cloned() {
            let op_paths = git_discard_paths(&targets);
            self.spawn_git_op(
                backend,
                Some(window),
                cx,
                "1.0 git: discard failed",
                move |backend| backend.git_discard(op_paths, staged),
            );
        }
    }
    /// Single-file actions report failures in the window. Bulk actions log them.
    fn spawn_git_op<F>(
        &mut self,
        backend: Backend,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
        log_failure: &'static str,
        op: F,
    ) where
        F: FnOnce(Backend) -> FsReply<()> + 'static,
    {
        let host_generation = self.host_generation;
        let reply = op(backend);
        if let Some(window) = window {
            cx.spawn_in(window, async move |this, cx| {
                let result = reply.resolve().await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Err(error) = &result {
                        log::warn!("{log_failure}: {error}");
                        window.push_notification(
                            Notification::error(tr_args(
                                "操作失败：{error}",
                                &[("error", error.to_string())],
                            )),
                            cx,
                        );
                    }
                    if this.host_generation == host_generation {
                        this.refresh_git(cx);
                    }
                });
            })
            .detach();
        } else {
            cx.spawn(async move |this, cx| {
                let result = reply.resolve().await;
                let _ = this.update(cx, |this, cx| {
                    if let Err(error) = &result {
                        log::warn!("{log_failure}: {error}");
                    }
                    if this.host_generation == host_generation {
                        this.refresh_git(cx);
                    }
                });
            })
            .detach();
        }
    }

    /// Commit the staged index with the GIT panel's message. The message is
    /// cleared only after Git accepts the commit, so a failure keeps the
    /// user's text for a retry.
    pub(crate) fn commit_git(&mut self, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.commit_message.read(cx).value().trim().to_string();
        if message.is_empty() {
            if let Some(space) = self.host.spaces.get_mut(&self.host.active_ws) {
                space.git_message_error = Some(tr("提交信息为空").into());
            }
            self.refresh_tool_panels(cx);
            cx.notify();
            return;
        }
        let ws = self.host.active_ws.clone();
        if self
            .host
            .spaces
            .get(&ws)
            .is_some_and(|space| space.git_committing || space.git_operation.is_some())
        {
            return;
        }
        if let Some(space) = self.host.spaces.get_mut(&ws) {
            space.git_committing = true;
            space.git_message_error = None;
        }
        self.refresh_tool_panels(cx);
        cx.notify();
        if let Some(backend) = self.host.spaces.get(&ws).and_then(Space::backend).cloned() {
            self.commit_backend_git(backend, ws, message, push, window, cx);
        } else {
            let error = if self.is_remote() {
                tr("远程 Git 需要 server 后端")
            } else {
                tr("工作区不存在")
            };
            self.finish_commit(&ws, Err(error), push, window, cx);
        }
    }
    fn finish_commit(
        &mut self,
        ws: &str,
        result: Result<(), String>,
        push: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => {
                self.commit_message
                    .update(cx, |state, cx| state.set_value("", window, cx));
                if let Some(space) = self.host.spaces.get_mut(ws) {
                    space.git_committing = false;
                    space.git_message_error = None;
                }
                window.push_notification(
                    Notification::info(if push {
                        tr("已提交并推送")
                    } else {
                        tr("已提交")
                    }),
                    cx,
                );
            }
            Err(error) => {
                if let Some(space) = self.host.spaces.get_mut(ws) {
                    space.git_committing = false;
                    space.git_message_error = Some(error.clone().into());
                }
                window.push_notification(Notification::error(error), cx);
            }
        }
        self.refresh_git(cx);
        self.refresh_tool_panels(cx);
        cx.notify();
    }

    fn commit_backend_git(
        &mut self,
        backend: Backend,
        ws: String,
        message: String,
        push: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host_generation = self.host_generation;
        let commit = backend.git_commit(&message, CommitOptions::default());
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<(), String> = match commit.resolve().await {
                Ok(_) => {
                    if push {
                        match backend.git_push().resolve().await {
                            Ok(()) => Ok(()),
                            Err(error) => Err(tr_args(
                                "提交已完成，推送失败：{error}",
                                &[("error", error.to_string())],
                            )),
                        }
                    } else {
                        Ok(())
                    }
                }
                Err(error) => Err(error.to_string()),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.host_generation != host_generation {
                    return;
                }
                this.finish_commit(&ws, result, push, window, cx);
            });
        })
        .detach();
    }
    pub(super) fn git_tool_data(&self, space: &Space) -> GitToolData {
        GitToolData {
            more_history: space.git.more_history,
            loading_history: space.git.loading_history,
            operation: space.git.operation.clone(),
            running: space.git_operation.clone(),
            upstream: space.git.upstream.clone(),
            ws_id: self.host.active_ws.clone(),
            repo: space.git.repo,
            branch: space.git.branch.clone(),
            ahead: space.git.ahead,
            behind: space.git.behind,
            commits: space
                .git
                .commits
                .iter()
                .map(|commit| GitToolCommit {
                    hash: commit.hash.clone(),
                    date: commit.date.clone(),
                    subject: commit.subject.clone(),
                })
                .collect(),
            files: space
                .git
                .files
                .iter()
                .map(|file| GitToolFile {
                    path: file.path.clone(),
                    code: file.code,
                    orig_path: file.orig_path.clone(),
                    staged: file.staged,
                })
                .collect(),
            error: space.git.error.clone(),
            message: self.commit_message.clone(),
            committing: space.git_committing,
            message_error: space.git_message_error.clone(),
        }
    }
}

#[cfg(test)]
mod git_discard_tests {
    use super::{GitFileRow, expand_git_section_paths};

    fn row(path: &str, staged: bool) -> GitFileRow {
        GitFileRow {
            path: path.to_string(),
            code: 'M',
            label: 'M',
            orig_path: None,
            staged,
        }
    }

    #[test]
    fn expand_git_section_paths_adds_a_rename_source_only_in_its_section() {
        let mut renamed = row("src/new.rs", false);
        renamed.orig_path = Some("src/old.rs".to_string());
        let files = vec![renamed, row("src/main.rs", true)];
        assert_eq!(
            expand_git_section_paths(&files, &["src/new.rs".to_string()], false),
            vec!["src/new.rs".to_string(), "src/old.rs".to_string()]
        );
        // The same path requested in the staged section has no rename source.
        assert_eq!(
            expand_git_section_paths(&files, &["src/new.rs".to_string()], true),
            vec!["src/new.rs".to_string()]
        );
    }
}

#[cfg(test)]
mod server_git_tests {
    use super::{git_discard_paths, server_git_info};
    use cob_fs::FsError;
    use cob_server_protocol::{GitCommitEntry, GitFileEntry, GitLogResult, GitStatusResult};

    fn status_result(is_repo: bool) -> GitStatusResult {
        if !is_repo {
            return GitStatusResult {
                workspace_id: "ws-1".to_string(),
                generation: 5,
                is_repo: false,
                root: "/srv/repo".to_string(),
                branch: String::new(),
                upstream: None,
                ahead: 0,
                behind: 0,
                operation: String::new(),
                files: Vec::new(),
                ignored: Vec::new(),
                error: None,
            };
        }
        GitStatusResult {
            workspace_id: "ws-1".to_string(),
            generation: 5,
            is_repo: true,
            root: "/srv/repo".to_string(),
            branch: "main".to_string(),
            upstream: Some("origin/main".to_string()),
            ahead: 3,
            behind: 2,
            operation: "merge".to_string(),
            files: vec![
                GitFileEntry {
                    path: "src/staged.rs".to_string(),
                    orig_path: None,
                    index: 'M',
                    worktree: ' ',
                    staged: true,
                    unstaged: false,
                    kind: "modified".to_string(),
                    label: "M".to_string(),
                },
                GitFileEntry {
                    path: "src/new.rs".to_string(),
                    orig_path: Some("src/old.rs".to_string()),
                    index: ' ',
                    worktree: 'R',
                    staged: false,
                    unstaged: true,
                    kind: "renamed".to_string(),
                    label: "R".to_string(),
                },
                GitFileEntry {
                    path: "conflict.rs".to_string(),
                    orig_path: None,
                    index: 'U',
                    worktree: 'U',
                    staged: true,
                    unstaged: true,
                    kind: "conflict".to_string(),
                    label: "U".to_string(),
                },
            ],
            ignored: vec!["target/".to_string()],
            error: None,
        }
    }

    fn log_result() -> GitLogResult {
        GitLogResult {
            workspace_id: "ws-1".to_string(),
            generation: 5,
            commits: vec![
                GitCommitEntry {
                    hash: "bbb".to_string(),
                    author: "Ada".to_string(),
                    date: "2026-12-19T10:00:00+08:00".to_string(),
                    subject: "second".to_string(),
                },
                GitCommitEntry {
                    hash: "aaa".to_string(),
                    author: "Grace".to_string(),
                    date: "2026-12-18T09:00:00+08:00".to_string(),
                    subject: "first".to_string(),
                },
            ],
        }
    }

    #[test]
    fn server_git_info_maps_status_and_log_through_server_git() {
        let info = server_git_info(Ok(status_result(true)), Ok(log_result()));
        assert!(info.repo);
        assert_eq!(info.branch.to_string(), "main");
        assert_eq!(info.ahead, 3);
        assert_eq!(info.behind, 2);
        assert_eq!(info.ignored, vec!["target/".to_string()]);
        assert_eq!(info.commits.len(), 2);
        assert_eq!(info.commits[0].hash, "bbb");
        assert_eq!(info.commits[0].subject, "second");
        assert_eq!(info.commits[1].hash, "aaa");
        assert_eq!(info.changed_files, 3);
        assert_eq!(info.files.len(), 4);
        assert_eq!(info.files[0].path, "src/staged.rs");
        assert_eq!(info.files[0].staged, true);
        assert_eq!(info.files[0].code, 'M');
        assert_eq!(info.files[1].path, "src/new.rs");
        assert_eq!(info.files[1].orig_path.as_deref(), Some("src/old.rs"));
        assert_eq!(info.files[1].staged, false);
        assert_eq!(info.files[1].code, 'R');
        assert_eq!(info.files[2].code, '!');
        assert_eq!(info.files[2].staged, true);
        assert_eq!(info.files[2].label, 'U');
        assert_eq!(info.files[3].code, '!');
        assert_eq!(info.files[3].staged, false);
        assert!(info.error.is_none());
    }

    #[test]
    fn server_git_info_non_repository_clears_the_panel() {
        let info = server_git_info(
            Ok(status_result(false)),
            Err(FsError::Io(
                "workspace is not a git repository: /srv/repo".to_string(),
            )),
        );
        assert!(!info.repo);
        assert_eq!(info.branch.to_string(), "—");
        assert!(info.files.is_empty());
        assert!(info.commits.is_empty());
        assert!(info.error.is_none());
    }

    #[test]
    fn server_git_info_protocol_error_keeps_panel_and_shows_message() {
        let info = server_git_info(
            Err(FsError::Io("server connection closed".to_string())),
            Ok(log_result()),
        );
        assert!(info.repo);
        assert_eq!(info.branch.to_string(), "—");
        assert!(info.files.is_empty());
        assert!(info.commits.is_empty());
        assert_eq!(
            info.error.map(|error| error.to_string()),
            Some("server connection closed".to_string())
        );
    }

    #[test]
    fn server_git_info_not_a_repository_error_clears_the_panel() {
        let error = "workspace is not a git repository: /srv/repo".to_string();
        let info = server_git_info(Err(FsError::Io(error.clone())), Err(FsError::Io(error)));
        assert!(!info.repo);
        assert!(info.error.is_none());
    }

    #[test]
    fn server_git_info_log_error_keeps_status_without_commits() {
        let info = server_git_info(
            Ok(status_result(true)),
            Err(FsError::Io("server request timed out".to_string())),
        );
        assert!(info.repo);
        assert_eq!(info.branch.to_string(), "main");
        assert_eq!(info.files.len(), 4);
        assert!(info.commits.is_empty());
        assert!(info.error.is_none());
    }

    #[test]
    fn server_git_info_preserves_status_warning() {
        let mut status = status_result(true);
        status.error = Some("warning text".to_string());
        let info = server_git_info(Ok(status), Ok(log_result()));
        assert!(info.repo);
        assert_eq!(
            info.error.map(|error| error.to_string()),
            Some("warning text".to_string())
        );
    }

    #[test]
    fn server_git_discard_paths_include_rename_source_once() {
        let targets = vec![
            (
                "src/new.rs".to_string(),
                Some("src/old.rs".to_string()),
                'R',
            ),
            (
                "src/new.rs".to_string(),
                Some("src/old.rs".to_string()),
                'R',
            ),
            (
                "src/same.rs".to_string(),
                Some("src/same.rs".to_string()),
                'M',
            ),
            ("new.rs".to_string(), None, '?'),
        ];
        assert_eq!(
            git_discard_paths(&targets),
            vec![
                "src/new.rs".to_string(),
                "src/old.rs".to_string(),
                "src/same.rs".to_string(),
                "new.rs".to_string(),
            ]
        );
    }
}
