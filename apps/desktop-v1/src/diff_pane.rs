//! A read-only Git diff tab rendered by gpui-kit's `Diff`.
//!
//! The viewer is presentation only: `cob-git::FileDiff` is the single source
//! of hunks, and every action below (stage, unstage, discard, undo) is a
//! `cob-git` operation bound to the path and side the hunk was parsed from.
//! The patch the viewer paints is generated from that same `FileDiff`, so a
//! hunk's annotation index is always its index in `FileDiff::hunks`.
//!
//! A discard keeps the forward patch. Pressing undo re-applies it to the
//! index or the working tree, matching VS Code's per-hunk revert behaviour.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use cob_git::{FileDiff, GitRepo};
use gpui_kit::assets::IconName;
use gpui_kit::component::diff::{
    Diff, DiffAnnotation, DiffFile, DiffLinePosition, DiffMode, DiffSide, DiffState,
};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
    h_flex,
    label::Label,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Entity, EventEmitter, IntoElement, Render, SharedString, WeakEntity,
    Window, div, px,
};

/// Signals the shell that repository state changed outside this pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffEvent {
    /// A hunk or file action wrote to the index or the working tree; the GIT
    /// panel must reload.
    GitChanged,
}

impl EventEmitter<DiffEvent> for DiffPane {}

/// The forward patch of the last discard, kept so the revert can be undone.
struct DiffUndo {
    patch: String,
    staged: bool,
}

pub struct DiffPane {
    repo_root: PathBuf,
    path: String,
    orig_path: Option<String>,
    /// Whether the tab shows HEAD → index (staged) or index → working tree.
    staged: bool,
    conflict: bool,
    title: SharedString,
    state: Option<Entity<DiffState>>,
    /// Aligned diff used for hunk ranges and actions. `None` when the file is
    /// unchanged, binary or too large to align.
    file_diff: Option<FileDiff>,
    mode: DiffMode,
    additions: usize,
    deletions: usize,
    error: Option<SharedString>,
    undo: Option<DiffUndo>,
    working: bool,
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
            conflict: false,
            title,
            state: None,
            file_diff: None,
            mode: DiffMode::Unified,
            additions: 0,
            deletions: 0,
            error: None,
            undo: None,
            working: false,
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

    /// Reload the diff from disk. Cheap enough to run on the UI thread for the
    /// local backend: it is one `git diff` plus a pure alignment step, and the
    /// shell's refresh paths already run Git synchronously.
    pub(crate) fn load(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.undo = None;
        self.additions = 0;
        self.deletions = 0;
        self.file_diff = None;
        self.state = None;

        let repo = match GitRepo::new(&self.repo_root) {
            Ok(repo) => repo,
            Err(error) => {
                self.error = Some(format!("无法打开 Git 仓库：{error}").into());
                cx.notify();
                return;
            }
        };
        // A conflicted file's index has no single stage-0 blob; staging or
        // reverting a hunk would write into conflict markers, so the actions
        // stay disabled until the conflict is resolved.
        self.conflict = repo.status().ok().is_some_and(|status| {
            status
                .files
                .iter()
                .any(|file| file.path == self.path && file.kind == "conflict")
        });
        let diff = match repo.file_diff(&self.path, self.orig_path.as_deref(), self.staged) {
            Ok(diff) => diff,
            Err(error) => {
                self.error = Some(format!("无法读取改动：{error}").into());
                cx.notify();
                return;
            }
        };
        self.additions = diff.additions;
        self.deletions = diff.deletions;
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
            // No hunks: the file is unchanged, or the change is only a mode
            // bit. The tab stays open with an explanatory line.
            self.file_diff = Some(diff);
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
        let mode = self.mode;
        let state = cx.new(|cx| DiffState::new(files, cx).with_mode(mode));
        self.file_diff = Some(diff);
        self.state = Some(state);
        cx.notify();
    }

    fn toggle_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        if let Some(state) = &self.state {
            state.update(cx, |state, cx| state.set_mode(mode, cx));
        }
        cx.notify();
    }

    /// Stage an unstaged hunk, or unstage a staged one.
    fn apply_hunk(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.working || self.conflict {
            return;
        }
        let patch = {
            let Some(diff) = self.file_diff.as_ref() else {
                return;
            };
            match diff.patch_for_hunk(index) {
                Ok(patch) => patch,
                Err(error) => {
                    self.error = Some(error.to_string().into());
                    cx.notify();
                    return;
                }
            }
        };
        self.working = true;
        let result = GitRepo::new(&self.repo_root).and_then(|repo| {
            // A staged diff's patch points HEAD → index, so applying it in
            // reverse removes the hunk from the index.
            repo.apply_index_hunk_patch(&patch, self.staged)
        });
        self.working = false;
        match result {
            Ok(()) => {
                self.load(cx);
                cx.emit(DiffEvent::GitChanged);
            }
            Err(error) => {
                self.error = Some(format!("操作失败：{error}").into());
                cx.notify();
            }
        }
    }

    /// Throw away one hunk in the working tree, or remove it from the index
    /// when the tab shows the staged side. The forward patch becomes undo.
    fn discard_hunk(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.working || self.conflict {
            return;
        }
        let (undo, result) = {
            let Some(diff) = self.file_diff.as_ref() else {
                return;
            };
            let undo = diff.patch_for_hunk(index).ok();
            let result = GitRepo::new(&self.repo_root).and_then(|repo| {
                if self.staged {
                    repo.revert_index_hunk(diff, index)
                } else {
                    repo.revert_worktree_hunk(diff, index)
                }
            });
            (undo, result)
        };
        match result {
            Ok(()) => {
                // `load` clears the undo slot, so record the forward patch
                // after reloading.
                self.load(cx);
                self.undo = undo.map(|patch| DiffUndo {
                    patch,
                    staged: self.staged,
                });
                cx.emit(DiffEvent::GitChanged);
            }
            Err(error) => {
                self.error = Some(format!("丢弃失败：{error}").into());
                cx.notify();
            }
        }
    }

    fn undo_discard(&mut self, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        let Some(undo) = self.undo.take() else {
            return;
        };
        self.working = true;
        let result = GitRepo::new(&self.repo_root).and_then(|repo| {
            if undo.staged {
                repo.apply_index_patch(&undo.patch)
            } else {
                repo.apply_worktree_patch(&undo.patch)
            }
        });
        self.working = false;
        match result {
            Ok(()) => {
                self.load(cx);
                cx.emit(DiffEvent::GitChanged);
            }
            Err(error) => {
                self.error = Some(format!("撤销失败：{error}").into());
                self.undo = Some(undo);
                cx.notify();
            }
        }
    }

    /// Stage or unstage the whole file, including a rename's original path.
    fn apply_file(&mut self, cx: &mut Context<Self>) {
        if self.working || self.conflict {
            return;
        }
        let mut paths = vec![self.path.clone()];
        if let Some(orig) = &self.orig_path {
            paths.push(orig.clone());
        }
        self.working = true;
        let result = GitRepo::new(&self.repo_root).and_then(|repo| {
            if self.staged {
                repo.unstage(&paths)
            } else {
                repo.stage(&paths)
            }
        });
        self.working = false;
        match result {
            Ok(()) => {
                self.load(cx);
                cx.emit(DiffEvent::GitChanged);
            }
            Err(error) => {
                self.error = Some(format!("操作失败：{error}").into());
                cx.notify();
            }
        }
    }

    fn confirm_discard(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.working || self.conflict {
            return;
        }
        let this = cx.entity().downgrade();
        let verb = if self.staged {
            "从暂存区移除这个改动块？可以撤销。"
        } else {
            "丢弃这个改动块？工作区内容会被改写，但可以撤销。"
        };
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let cancel = this.clone();
            let confirm = this.clone();
            dialog
                .title("丢弃改动块")
                .w(px(420.0))
                .child(Label::new(verb).text_sm())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("v1-diff-discard-cancel")
                                .label("取消")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = cancel.update(cx, |_, cx| cx.notify());
                                }),
                        )
                        .child(
                            Button::new("v1-diff-discard-confirm")
                                .danger()
                                .label("丢弃")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = confirm.update(cx, |this, cx| {
                                        this.discard_hunk(index, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// One annotation anchor per change hunk, at the first changed line.
    fn anchors(&self) -> Vec<(usize, DiffLinePosition)> {
        let Some(diff) = &self.file_diff else {
            return Vec::new();
        };
        let mut anchors = Vec::new();
        for (index, hunk) in diff.hunks.iter().enumerate() {
            let Some(row) = diff.rows.get(hunk.first_change_row()) else {
                continue;
            };
            // A rename has different paths on the two sides; the viewer keys
            // Original lines by `old_path` and Modified lines by `path`.
            let position = match (row.new_line, row.old_line) {
                (Some(line), _) => {
                    DiffLinePosition::new(diff.path.clone(), DiffSide::Modified, line)
                }
                (None, Some(line)) => {
                    DiffLinePosition::new(diff.old_path.clone(), DiffSide::Original, line)
                }
                _ => continue,
            };
            anchors.push((index, position));
        }
        anchors
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let danger = cx.theme().danger;
        let success = cx.theme().success;
        let can_act = !self.conflict && !self.working && self.file_diff.is_some();
        let mode = self.mode;
        let staged = self.staged;

        h_flex()
            .flex_shrink_0()
            .px_3()
            .py_1()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(border)
            .child(Icon::new(IconName::FileText).xsmall().text_color(muted))
            .child(Label::new(self.path.clone()).text_xs())
            .child(
                Label::new(if staged { "已暂存" } else { "工作区" })
                    .text_xs()
                    .text_color(if staged { success } else { muted }),
            )
            .child(
                Label::new(format!("+{} −{}", self.additions, self.deletions))
                    .text_xs()
                    .text_color(muted),
            )
            .children(self.conflict.then(|| {
                Label::new("冲突文件，请先解决冲突")
                    .text_xs()
                    .text_color(danger)
            }))
            .child(div().flex_1())
            .child({
                let button = Button::new("v1-diff-unified").xsmall();
                (if mode == DiffMode::Unified {
                    button.primary()
                } else {
                    button.ghost()
                })
                .label("统一")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_mode(DiffMode::Unified, cx);
                }))
            })
            .child({
                let button = Button::new("v1-diff-split").xsmall();
                (if mode == DiffMode::Split {
                    button.primary()
                } else {
                    button.ghost()
                })
                .label("并排")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_mode(DiffMode::Split, cx);
                }))
            })
            .children(
                (!self.conflict && self.file_diff.as_ref().is_some_and(|d| !d.hunks.is_empty()))
                    .then(|| {
                        Button::new("v1-diff-file-action")
                            .xsmall()
                            .secondary()
                            .label(if staged {
                                "取消暂存文件"
                            } else {
                                "暂存文件"
                            })
                            .disabled(!can_act)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.apply_file(cx);
                            }))
                    }),
            )
            .children(self.undo.is_some().then(|| {
                Button::new("v1-diff-undo")
                    .xsmall()
                    .ghost()
                    .icon(IconName::Undo2)
                    .tooltip("撤销上一次丢弃")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.undo_discard(cx);
                    }))
            }))
            .child(
                Button::new("v1-diff-refresh")
                    .xsmall()
                    .ghost()
                    .icon(IconName::RefreshCw)
                    .tooltip("重新加载 diff")
                    .disabled(self.working)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.load(cx);
                    })),
            )
            .into_any_element()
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
        body = body.child(self.toolbar(cx));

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

        let content = if let Some(state) = &self.state {
            let anchors = self.anchors();
            let annotations: Vec<DiffAnnotation> = anchors
                .iter()
                .map(|(index, position)| {
                    DiffAnnotation::line(("v1-diff-hunk", *index), position.clone())
                })
                .collect();
            let lookup: Rc<HashMap<DiffLinePosition, usize>> = Rc::new(
                anchors
                    .iter()
                    .map(|(index, position)| (position.clone(), *index))
                    .collect(),
            );
            let weak = cx.entity().downgrade();
            let staged = self.staged;
            let disabled = self.conflict || self.working;
            Diff::new(state)
                .syntax_highlight(true)
                .header_visible(false)
                .annotations(annotations)
                .render_annotation(move |annotation, _window, cx| {
                    let index = annotation
                        .position()
                        .and_then(|position| lookup.get(position).copied());
                    let Some(index) = index else {
                        return div().into_any_element();
                    };
                    let button_bg = cx.theme().sidebar;
                    let muted = cx.theme().muted_foreground;
                    let danger = cx.theme().danger;
                    let stage_weak: WeakEntity<DiffPane> = weak.clone();
                    let discard_weak = weak.clone();
                    h_flex()
                        .id(("v1-diff-hunk-actions", index))
                        .px_3()
                        .py_1()
                        .gap_2()
                        .items_center()
                        .bg(button_bg)
                        .text_xs()
                        .child(
                            Label::new(format!("改动块 {}", index + 1))
                                .text_xs()
                                .text_color(muted),
                        )
                        .child(
                            Button::new(("v1-diff-stage-hunk", index))
                                .xsmall()
                                .secondary()
                                .label(if staged {
                                    "取消暂存此块"
                                } else {
                                    "暂存此块"
                                })
                                .disabled(disabled)
                                .on_click(move |_, _window, cx| {
                                    let _ = stage_weak.update(cx, |this, cx| {
                                        this.apply_hunk(index, cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new(("v1-diff-discard-hunk", index))
                                .xsmall()
                                .ghost()
                                .label("丢弃此块")
                                .text_color(danger)
                                .disabled(disabled)
                                .on_click(move |_, window, cx| {
                                    let _ = discard_weak.update(cx, |this, cx| {
                                        this.confirm_discard(index, window, cx);
                                    });
                                }),
                        )
                        .into_any_element()
                })
                .size_full()
                .into_any_element()
        } else if self.file_diff.is_some() {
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
