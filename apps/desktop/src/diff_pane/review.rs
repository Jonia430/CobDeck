//! Git commands always refer to an index in the host's original hunk list.
//! Expanding context and editing the working copy must never renumber it.
use super::*;
use crate::editor::EditorPane;
use cob_fs::FileContent;
use cob_server_protocol::{GitAction, HunkAction};
use gpui_kit::component::{
    WindowExt as _,
    dialog::DialogFooter,
    diff::DiffGutterMarker,
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::{App, ElementId, assets::IconName};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Review {
    pub(super) pending: Option<(Arc<model::Source>, Option<FileContent>)>,
    pub(super) split: Option<split::SplitView>,
    pub(super) expanded: bool,
    pub(super) wrap: bool,
    pub(super) revision: Option<String>,
    pub(super) reload_when_clean: bool,
    anchors: Vec<DiffLinePosition>,
    editor_subscription: Option<Subscription>,
    busy: bool,
    message: Option<String>,
}

impl Review {
    pub(super) fn update_document(
        &mut self,
        doc: Option<&DiffDocument>,
        content: Option<FileContent>,
        cx: &mut Context<DiffPane>,
    ) -> bool {
        let (revision, source) = match doc {
            Some(DiffDocument::Review {
                revision, source, ..
            }) => (revision.clone(), source.as_ref()),
            _ => (None, None),
        };
        if revision != self.revision {
            self.revision = revision;
            self.message = None;
            cx.notify();
        }
        if let Some(source) = source {
            if self
                .split
                .as_ref()
                .is_some_and(|s| s.matches(source, content.as_ref(), cx))
            {
                self.pending = None;
                return true;
            }
            // Construct GPUI editors on the UI thread when a window is available.
            self.pending = Some((source.clone(), content));
            false
        } else {
            self.pending = None;
            self.editor_subscription = None;
            self.split.take().is_none()
        }
    }

    pub(super) fn index_patch(&mut self, patch: &str, files: &[DiffFile]) {
        self.anchors.clear();
        let [file] = files else {
            return;
        };
        if self.revision.is_none() {
            return;
        }
        let mut first = None;
        for line in patch.lines() {
            if let Some(start) = parse_hunk_header(line) {
                first = Some(start);
            } else if let Some((old, new)) = first {
                let (side, number) = match line.as_bytes().first() {
                    Some(b'-') => (DiffSide::Original, old),
                    Some(b'+') => (DiffSide::Modified, new),
                    Some(b' ') => {
                        first = Some((old + 1, new + 1));
                        continue;
                    }
                    _ => continue,
                };
                self.anchors
                    .push(DiffLinePosition::new(file.path().clone(), side, number));
                first = None;
            }
        }
    }
}

impl DiffPane {
    pub(crate) fn editor(&self) -> Option<&Entity<EditorPane>> {
        self.review.split.as_ref()?.editor.as_ref()
    }

    pub(crate) fn set_editor_subscription(&mut self, subscription: Subscription) {
        self.review.editor_subscription = Some(subscription);
    }

    pub(super) fn prepare_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != DiffMode::Split {
            return;
        }
        if let Some((source, content)) = self.review.pending.take() {
            if self.editor().is_some_and(|e| e.read(cx).is_dirty()) {
                return;
            }
            let old_editor = self.editor().cloned();
            if let Some(split) = &mut self.review.split
                && split.editor.is_some() == content.is_some()
            {
                split.reload(source, content, self.review.expanded, window, cx);
            } else {
                self.review.split = Some(split::SplitView::new(self, source, content, window, cx));
            }
            if self.editor() != old_editor.as_ref() {
                self.review.editor_subscription = None;
                if self.editor().is_some() {
                    cx.emit(DiffPaneEvent::EditorAttached);
                }
            }
            if self.find_open {
                self.refresh_find_results(false, cx);
            }
        }
        if let Some(split) = &mut self.review.split {
            split.prepare(self.review.wrap, window, cx);
        }
    }

    pub(crate) fn fail_review(&mut self, message: String, cx: &mut Context<Self>) {
        self.review.busy = false;
        self.review.message = Some(message);
        cx.notify();
    }

    pub(crate) fn finish_hunk(&mut self, cx: &mut Context<Self>) {
        self.review.busy = false;
        self.review.message = None;
        self.reload_after_write(cx);
    }

    pub(super) fn reload_after_write(&mut self, cx: &mut Context<Self>) {
        self.review.revision = None;
        // The shell refreshes every diff for the active workspace. Only
        // issue our own request if the pane has moved into the background.
        let previous = self.load_generation;
        let owner = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = owner.update(cx, |pane, cx| {
                if pane.load_generation == previous {
                    pane.load(cx);
                }
            });
        });
        cx.notify();
    }

    fn actions_enabled(&self, cx: &App) -> bool {
        !self.review.busy
            && !self.review.reload_when_clean
            && (self.review.pending.is_none() || self.mode != DiffMode::Split)
            && !self
                .editor()
                .is_some_and(|e| e.read(cx).is_dirty() || e.read(cx).is_saving())
    }

    fn apply_hunk(
        &mut self,
        index: usize,
        action: HunkAction,
        revision: &str,
        cx: &mut Context<Self>,
    ) {
        if !self.actions_enabled(cx)
            || self.review.revision.as_deref() != Some(revision)
            || index >= self.review.anchors.len()
            || self.staged != (action == HunkAction::Unstage)
        {
            return;
        }
        self.review.busy = true;
        self.review.message = None;
        cx.emit(DiffPaneEvent::Hunk(GitAction::Hunk {
            path: self.path.clone(),
            revision: revision.into(),
            index,
            action,
        }));
        cx.notify();
    }

    fn confirm_discard(
        &self,
        index: usize,
        revision: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = self.path.clone();
        let weak = cx.entity().downgrade();
        let description = if self.patch_text.starts_with("--- /dev/null\n") {
            tr("丢弃此块将删除这个未跟踪的文件，无法撤销。")
        } else {
            tr("将用暂存区内容还原此块，其他更改将保留。")
        };
        window.open_dialog(cx, move |dialog, _, cx| {
            let weak = weak.clone();
            let revision = revision.clone();
            dialog
                .title(tr("丢弃此块？"))
                .w(px(440.))
                .child(div().text_sm().child(path.clone()))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(description.clone()),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("hunk-cancel")
                                .label(tr("取消"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("hunk-confirm")
                                .danger()
                                .label(tr("丢弃此块"))
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = weak.update(cx, |this, cx| {
                                        this.apply_hunk(index, HunkAction::Revert, &revision, cx)
                                    });
                                }),
                        ),
                )
        });
    }

    /// Only the center rail owns the split-view controls. Its rows and the
    /// placeholder spacers are never part of either text document.
    pub(super) fn hunk_controls(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(revision) = self.review.revision.clone() else {
            return div().into_any_element();
        };
        let version = revision.clone();
        let disabled = !self.actions_enabled(cx);
        let (action, icon, title) = if self.staged {
            (HunkAction::Unstage, IconName::Minus, tr("取消暂存此块"))
        } else {
            (HunkAction::Stage, IconName::Plus, tr("暂存此块"))
        };
        h_flex()
            .w_full()
            .justify_center()
            .items_center()
            .child(
                Button::new(("hunk-stage", index))
                    .ghost()
                    .xsmall()
                    .compact()
                    .icon(Icon::new(icon).text_color(if self.staged {
                        cx.theme().foreground
                    } else {
                        cx.theme().success
                    }))
                    .tooltip(title)
                    .disabled(disabled)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.apply_hunk(index, action, &version, cx)
                    })),
            )
            .when(!self.staged, |bar| {
                bar.child(
                    Button::new(("hunk-revert", index))
                        .ghost()
                        .xsmall()
                        .compact()
                        .icon(Icon::new(IconName::Minus).text_color(cx.theme().danger))
                        .tooltip(tr("丢弃此块"))
                        .disabled(disabled)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.confirm_discard(index, revision.clone(), window, cx)
                        })),
                )
            })
            .into_any_element()
    }

    fn context_expanded(&self) -> bool {
        if self.mode == DiffMode::Split
            && let Some(split) = &self.review.split
        {
            split.all_expanded()
        } else {
            self.review.expanded
        }
    }

    fn toggle_context(&mut self, cx: &mut Context<Self>) {
        let expanded = !self.context_expanded();
        self.review.expanded = expanded;
        if let Some(state) = &self.state {
            state.update(cx, |s, cx| {
                s.set_context_lines((!expanded).then_some(3), cx)
            });
        }
        if let Some(split) = &mut self.review.split {
            split.expand_all(expanded, cx);
        }
        cx.notify();
    }

    pub(super) fn review_tools(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let dirty = self.editor().is_some_and(|e| e.read(cx).is_dirty());
        let expanded = self.context_expanded();
        let expandable = ((self.is_commit() || self.is_comparison()) && self.state.is_some())
            || self
                .review
                .split
                .as_ref()
                .is_some_and(|s| !s.source.folds.is_empty())
            || self
                .review
                .pending
                .as_ref()
                .is_some_and(|(source, _)| !source.folds.is_empty());
        h_flex()
            .gap_1()
            .when(dirty, |tools| {
                tools.child(
                    Button::new("diff-save")
                        .xsmall()
                        .primary()
                        .label(tr("保存"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(editor) = this.editor() {
                                editor.update(cx, |e, cx| e.save(window, cx, false));
                            }
                        })),
                )
            })
            .when(expandable, |tools| {
                tools.child(
                    Button::new("diff-context")
                        .ghost()
                        .xsmall()
                        .icon(IconName::ChevronsUpDown)
                        .tooltip(if expanded {
                            tr("折叠未更改行")
                        } else {
                            tr("展开未更改行")
                        })
                        .selected(expanded)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_context(cx))),
                )
            })
            .child(
                Button::new("diff-wrap")
                    .ghost()
                    .xsmall()
                    .label(tr("换行"))
                    .selected(self.review.wrap)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.review.wrap = !this.review.wrap;
                        cx.notify();
                    })),
            )
            .when(self.is_commit() && !self.stash, |tools| {
                [("cherry-pick", tr("拣选")), ("revert", tr("撤销提交"))]
                    .into_iter()
                    .fold(tools, |tools, (op, label)| {
                        tools.child(Button::new(op).ghost().xsmall().label(label).on_click(
                            cx.listener(move |this, _, _, cx| {
                                if let Some(commit) = &this.commit {
                                    cx.emit(DiffPaneEvent::CommitAction {
                                        operation: op.into(),
                                        hash: commit.clone(),
                                    });
                                }
                            }),
                        ))
                    })
            })
    }

    pub(super) fn review_message(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let message = self.review.message.clone()?;
        Some(
            h_flex()
                .px_3()
                .py_1()
                .gap_2()
                .text_xs()
                .text_color(cx.theme().danger)
                .child(div().flex_1().child(message))
                .child(
                    Button::new("diff-retry")
                        .ghost()
                        .xsmall()
                        .label(tr("刷新"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.review.message = None;
                            this.load(cx);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// The unified viewer reserves just one square beside each line. Put its
    /// hunk operations in that lane instead of inserting rows into the patch.
    pub(super) fn review_diff(&self, state: &Entity<DiffState>, cx: &mut Context<Self>) -> Diff {
        let diff = Diff::new(state)
            .soft_wrap(self.review.wrap)
            .render_header(diff_file_header);
        let Some(revision) = self.review.revision.clone() else {
            return diff;
        };
        let weak = cx.entity().downgrade();
        let staged = self.staged;
        let disabled = !self.actions_enabled(cx);
        let markers = self.review.anchors.iter().enumerate().map(|(ix, anchor)| {
            DiffGutterMarker::new(ix, anchor.clone()).with_label(tr("更改块操作"))
        });
        diff.gutter_markers(markers)
            .render_gutter_marker(move |marker, _, _| {
                let ElementId::Integer(ix) = marker.id() else {
                    return div().into_any_element();
                };
                let index = *ix as usize;
                let (revision, weak) = (revision.clone(), weak.clone());
                Button::new(("hunk-options", index))
                    .ghost()
                    .xsmall()
                    .compact()
                    .icon(IconName::Ellipsis)
                    .tooltip(marker.label().clone())
                    .disabled(disabled)
                    .dropdown_menu(move |mut menu, _, _| {
                        for (label, action, enabled) in [
                            (tr("暂存此块"), HunkAction::Stage, !staged),
                            (tr("取消暂存此块"), HunkAction::Unstage, staged),
                            (tr("丢弃此块"), HunkAction::Revert, !staged),
                        ] {
                            let (revision, weak) = (revision.clone(), weak.clone());
                            menu =
                                menu.item(PopupMenuItem::new(label).disabled(!enabled).on_click(
                                    move |_, window, cx| {
                                        let (revision, weak) = (revision.clone(), weak.clone());
                                        window.defer(cx, move |window, cx| {
                                            let _ = weak.update(cx, |this, cx| {
                                                if action == HunkAction::Revert {
                                                    this.confirm_discard(
                                                        index, revision, window, cx,
                                                    );
                                                } else {
                                                    this.apply_hunk(index, action, &revision, cx);
                                                }
                                            });
                                        });
                                    },
                                ));
                        }
                        menu
                    })
                    .into_any_element()
            })
    }
}
