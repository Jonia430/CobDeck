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

use std::path::PathBuf;

use cob_git::GitRepo;
use gpui_kit::component::diff::{Diff, DiffFile, DiffState};
use gpui_kit::component::{ActiveTheme as _, label::Label, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Entity, Focusable as _, IntoElement, Render, SharedString, Window, div,
};

pub struct DiffPane {
    repo_root: PathBuf,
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
}

impl DiffPane {
    pub fn new(
        repo_root: PathBuf,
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
            repo_root,
            path,
            orig_path,
            staged,
            title,
            state: None,
            empty: false,
            error: None,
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

        let repo = match GitRepo::new(&self.repo_root) {
            Ok(repo) => repo,
            Err(error) => {
                self.error = Some(format!("无法打开 Git 仓库：{error}").into());
                cx.notify();
                return;
            }
        };
        let diff = match repo.file_diff(&self.path, self.orig_path.as_deref(), self.staged) {
            Ok(diff) => diff,
            Err(error) => {
                self.error = Some(format!("无法读取改动：{error}").into());
                cx.notify();
                return;
            }
        };
        if diff.binary {
            self.error = Some("二进制文件，无法显示文本 diff".into());
            cx.notify();
            return;
        }
        if diff.truncated {
            self.error = Some("文件过大，已跳过 diff 显示".into());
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
                self.error = Some(format!("无法解析 diff：{error}").into());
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
                .child(Label::new("这个文件没有可显示的改动").text_sm())
                .child(
                    Label::new("工作区与暂存区的这一侧内容一致")
                        .text_xs()
                        .text_color(muted),
                )
                .into_any_element()
        } else if self.error.is_none() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(Label::new("正在读取 diff…").text_sm().text_color(warning))
                .into_any_element()
        } else {
            div().flex_1().into_any_element()
        };

        body.child(div().flex_1().min_h_0().child(content))
    }
}
