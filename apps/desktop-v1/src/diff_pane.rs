//! A read-only Git diff tab rendered by gpui-kit's `Diff`.
//!
//! 1.0 uses the kit component directly and keeps no diff actions of its own:
//! `cob-git::FileDiff` produces the unified patch, `DiffFile::parse` turns it
//! into the kit's document model, and the component owns the whole
//! presentation — native file header, syntax highlighting, line selection and
//! copy, unchanged-context expansion, file collapse and keyboard scrolling.
//!
//! Hunk stage / unstage / discard and the discard undo from 0.x are
//! deliberately not reproduced here (see `docs/1.0-REFACTOR.md`, P5). If the
//! native component is not enough, those actions can be added back later.

use std::time::Duration;

use cob_git::{FileDiff, GitRepo};
use cob_gitcmd::{PathPlatform, show_file};
use cob_remote::{RemoteFs, RemoteFsError};
use cob_ssh::SshControl;
use gpui_kit::component::diff::{Diff, DiffFile, DiffState};
use gpui_kit::component::{ActiveTheme as _, label::Label, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Entity, Focusable as _, IntoElement, Render, SharedString, Window, div,
};

use crate::backend::Backend;
use crate::i18n::{tr, tr_args};
use crate::runtime;

const REMOTE_DIFF_LIMIT: usize = 2 * 1024 * 1024;

pub struct DiffPane {
    backend: Backend,
    path: String,
    orig_path: Option<String>,
    /// Whether the tab shows HEAD → index (staged) or index → working tree.
    staged: bool,
    title: SharedString,
    state: Option<Entity<DiffState>>,
    /// The file has no textual change (the shown side is unchanged, or the
    /// change is only a mode bit).
    empty: bool,
    error: Option<SharedString>,
    /// Guards an older asynchronous remote read from replacing a newer load.
    load_generation: u64,
}

impl DiffPane {
    pub fn new(
        backend: Backend,
        path: String,
        orig_path: Option<String>,
        staged: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&path)
            .to_string()
            .into();
        let mut this = Self {
            backend,
            path,
            orig_path,
            staged,
            title,
            state: None,
            empty: false,
            error: None,
            load_generation: 0,
        };
        this.load(cx);
        this
    }

    pub fn title(&self) -> SharedString {
        self.title.clone()
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn staged(&self) -> bool {
        self.staged
    }

    pub fn orig_path(&self) -> Option<&str> {
        self.orig_path.as_deref()
    }

    /// Give the kit viewer keyboard focus so its native scroll, selection and
    /// copy keys work as soon as the diff tab becomes active. Returns false
    /// while there is no viewer (loading or an error) so the shell can keep
    /// the window's root focus instead.
    pub(crate) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(state) = &self.state else {
            return false;
        };
        let handle = state.read(cx).focus_handle(cx);
        handle.focus(window, cx);
        true
    }

    /// Reload the patch from disk. Cheap enough to run on the UI thread for
    /// the local backend: it is one `git diff` plus parsing.
    pub(crate) fn load(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.empty = false;
        self.state = None;
        self.load_generation = self.load_generation.wrapping_add(1);

        match &self.backend {
            Backend::Local(fs) => {
                let repo = match GitRepo::new(fs.root()) {
                    Ok(repo) => repo,
                    Err(error) => {
                        self.error = Some(
                            tr_args(
                                "无法打开 Git 仓库：{error}",
                                &[("error", error.to_string())],
                            )
                            .into(),
                        );
                        cx.notify();
                        return;
                    }
                };
                match repo.file_diff(&self.path, self.orig_path.as_deref(), self.staged) {
                    Ok(diff) => self.apply_diff(Some(diff), cx),
                    Err(error) => {
                        self.error = Some(
                            tr_args("无法读取改动：{error}", &[("error", error.to_string())])
                                .into(),
                        );
                        cx.notify();
                    }
                }
            }
            Backend::Remote(_) => self.load_remote(cx),
        }
    }

    fn load_remote(&mut self, cx: &mut Context<Self>) {
        let generation = self.load_generation;
        let backend = self.backend.clone();
        let path = self.path.clone();
        let orig_path = self.orig_path.clone();
        let staged = self.staged;
        let (tx, rx) = async_channel::bounded(1);
        runtime::runtime().spawn(async move {
            let result = load_remote_diff(backend, path, orig_path, staged).await;
            let _ = tx.send(result).await;
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.load_generation != generation {
                    return;
                }
                match result {
                    Ok(diff) => this.apply_diff(diff, cx),
                    Err(error) => {
                        this.error = Some(error.into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_diff(&mut self, diff: Option<FileDiff>, cx: &mut Context<Self>) {
        let Some(diff) = diff else {
            self.empty = true;
            cx.notify();
            return;
        };
        if diff.binary {
            self.error = Some(tr("二进制文件，无法显示文本 diff").into());
            cx.notify();
            return;
        }
        if diff.truncated {
            self.error = Some(tr("文件过大，已跳过 diff 显示").into());
            cx.notify();
            return;
        }
        let Some(patch) = cob_git::unified_patch(&diff) else {
            self.empty = true;
            cx.notify();
            return;
        };
        let language = self
            .path
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_string())
            .unwrap_or_default();
        let files = match DiffFile::parse(&patch) {
            Ok(files) => files,
            Err(error) => {
                self.error =
                    Some(tr_args("无法解析 diff：{error}", &[("error", error.to_string())]).into());
                cx.notify();
                return;
            }
        };
        let files: Vec<DiffFile> = files
            .into_iter()
            .map(|file| file.with_language(language.clone()))
            .collect();
        self.state = Some(cx.new(|cx| DiffState::new(files, cx)));
        cx.notify();
    }
}

async fn load_remote_diff(
    backend: Backend,
    path: String,
    orig_path: Option<String>,
    staged: bool,
) -> Result<Option<FileDiff>, String> {
    let remote = backend
        .remote()
        .cloned()
        .ok_or_else(|| tr("远程 diff 缺少 SFTP 后端").to_string())?;
    let old_path = orig_path.as_deref().unwrap_or(&path);
    let (old, old_truncated) = remote_show(
        remote.control(),
        remote.root(),
        staged.then_some("HEAD"),
        old_path,
    )
    .await?;
    let (new, new_truncated) = if staged {
        remote_show(remote.control(), remote.root(), None, &path).await?
    } else {
        read_remote_working(&remote, &path).await?
    };
    Ok(Some(FileDiff::build(
        &path,
        orig_path.as_deref().unwrap_or(&path),
        staged,
        old.as_deref(),
        new.as_deref(),
        old_truncated || new_truncated,
    )))
}

async fn remote_show(
    control: &SshControl,
    root: &str,
    revision: Option<&str>,
    path: &str,
) -> Result<(Option<Vec<u8>>, bool), String> {
    let command = show_file(root, revision, path, PathPlatform::Posix)
        .map_err(|error| error.to_string())?
        .shell(cob_session::posix_quote);
    let output = control
        .exec(&command, Duration::from_secs(15), REMOTE_DIFF_LIMIT)
        .await
        .map_err(|error| format!("{error:#}"))?;
    if output.timed_out || output.rejected {
        return Err(tr("读取远程 Git blob 超时或被拒绝").to_string());
    }
    let stderr = output.stderr_text();
    if stderr.is_empty() {
        let truncated = output.truncated || output.stdout.len() >= REMOTE_DIFF_LIMIT;
        Ok((Some(output.stdout), truncated))
    } else if remote_show_missing(&stderr) {
        Ok((None, output.truncated))
    } else {
        Err(stderr)
    }
}

async fn read_remote_working(
    remote: &RemoteFs,
    path: &str,
) -> Result<(Option<Vec<u8>>, bool), String> {
    match remote.read_file(path).await {
        Ok(file) => {
            let truncated = file.truncated || file.bytes.len() >= REMOTE_DIFF_LIMIT;
            Ok((Some(file.bytes), truncated))
        }
        Err(RemoteFsError::NotFound(_)) => Ok((None, false)),
        Err(RemoteFsError::TooLarge(_)) => Ok((None, true)),
        Err(error) => Err(format!("{error:?}")),
    }
}

fn remote_show_missing(stderr: &str) -> bool {
    stderr.contains("does not exist")
        || stderr.contains("exists on disk, but not in")
        || stderr.contains("unknown revision")
        || stderr.contains("not in the working tree")
}

impl Render for DiffPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let warning = cx.theme().warning;

        let mut body = v_flex().size_full().bg(bg).text_color(fg);

        if let Some(error) = self.error.clone() {
            body = body.child(
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(danger)
                    .child(error),
            );
        }

        let content: AnyElement = if let Some(state) = &self.state {
            // The kit component renders its own file header (name, status,
            // +/− statistics, collapse) and owns selection, copy and
            // scrolling; 1.0 adds no extra chrome around it.
            Diff::new(state).size_full().into_any_element()
        } else if self.empty {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(Label::new(tr("这个文件没有可显示的改动")).text_sm())
                .child(
                    Label::new(tr("工作区与暂存区的这一侧内容一致"))
                        .text_xs()
                        .text_color(muted),
                )
                .into_any_element()
        } else if self.error.is_none() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(
                    Label::new(tr("正在读取 diff…"))
                        .text_sm()
                        .text_color(warning),
                )
                .into_any_element()
        } else {
            div().flex_1().into_any_element()
        };

        body.child(div().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_show_missing_paths_are_treated_as_absent_sides() {
        for stderr in [
            "fatal: path 'new.rs' does not exist in 'HEAD'",
            "fatal: path 'old.rs' exists on disk, but not in 'HEAD'",
            "fatal: ambiguous argument 'HEAD:missing.rs': unknown revision",
            "fatal: path 'deleted.rs' is not in the working tree",
        ] {
            assert!(remote_show_missing(stderr), "{stderr}");
        }
        assert!(!remote_show_missing("fatal: unable to read repository"));
    }
}
