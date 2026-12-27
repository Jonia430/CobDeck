use super::*;
use crate::editor::EditorPane;
use cob_server_protocol::{GitAction, HunkAction};
use gpui_kit::{ElementId, assets::IconName};
use gpui_kit::component::{Disableable as _, diff::{DiffAnnotation, DiffLineRange}};

#[derive(Clone, Debug)]
struct Hunk {
    anchor: DiffLinePosition,
    target: usize,
    added: usize,
    removed: usize,
}

/// The viewer patch is generated from FileDiff, one @@ record per hunk.
/// Keep the same order even for pure deletions and files without a final LF.
fn index_hunks(patch: &str, path: &SharedString) -> Vec<Hunk> {
    let mut hunks = Vec::new();
    let mut current: Option<Hunk> = None;
    let (mut old, mut new) = (0, 0);
    let mut in_hunk = false;
    for line in patch.lines() {
        if let Some((start_old, start_new)) = parse_hunk_header(line) {
            hunks.extend(current.take());
            (old, new) = (start_old, start_new);
            in_hunk = true;
        } else if in_hunk {
            let (side, number) = match line.as_bytes().first() {
                Some(b'-') => (DiffSide::Original, old),
                Some(b'+') => (DiffSide::Modified, new),
                Some(b' ') => { old += 1; new += 1; continue; }
                _ => continue,
            };
            let anchor = DiffLinePosition::new(path.clone(), side, number);
            let hunk = current.get_or_insert_with(|| Hunk {
                anchor: anchor.clone(), target: new.max(1), added: 0, removed: 0,
            });
            hunk.anchor = anchor;
            if side == DiffSide::Modified { hunk.added += 1; new += 1; }
            else { hunk.removed += 1; old += 1; }
        }
    }
    hunks.extend(current);
    hunks
}

struct Note {
    position: DiffLinePosition,
    location: String,
    excerpt: String,
    text: String,
}

struct Composer {
    note: Note,
    input: Entity<InputState>,
    _sub: Subscription,
}

#[derive(Default)]
pub(super) struct Review {
    revision: Option<String>,
    hunks: Vec<Hunk>,
    notes: Vec<Note>,
    composer: Option<Composer>,
    editor: Option<(Entity<EditorPane>, Subscription)>,
    pub(super) busy: bool,
    confirm: Option<usize>,
    wrap: bool,
    message: Option<String>,
}

impl Review {
    pub(super) fn update_revision(&mut self, doc: Option<&DiffDocument>, cx: &mut Context<DiffPane>) {
        let revision = match doc {
            Some(DiffDocument::Review { revision, .. }) => Some(revision.clone()),
            _ => None,
        };
        if revision != self.revision {
            self.revision = revision;
            self.confirm = None;
            cx.notify();
        }
    }

    pub(super) fn index_patch(&mut self, patch: &str, files: &[DiffFile]) {
        self.hunks = match files {
            [file] => index_hunks(patch, file.path()),
            _ => vec![],
        };
    }
}

impl DiffPane {
    pub(crate) fn editor(&self) -> Option<&Entity<EditorPane>> {
        self.review.editor.as_ref().map(|(editor, _)| editor)
    }

    pub(super) fn effective_mode(&self) -> DiffMode {
        if self.editor().is_some() { DiffMode::Unified } else { self.mode }
    }

    pub(crate) fn set_editor(&mut self, editor: Entity<EditorPane>, subscription: Subscription, cx: &mut Context<Self>) {
        self.review.editor = Some((editor, subscription));
        self.review.message = None;
        if let Some(state) = &self.state {
            state.update(cx, |state, cx| state.set_mode(DiffMode::Unified, cx));
        }
        cx.notify();
    }

    fn leave_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor().is_some_and(|editor| editor.read(cx).is_dirty()) {
            self.fail_review(tr("请先保存或撤销编辑，再退出编辑模式"), cx);
            return;
        }
        self.review.editor = None;
        self.review.message = None;
        if let Some(state) = &self.state {
            state.update(cx, |state, cx| state.set_mode(self.mode, cx));
        }
        self.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn fail_review(&mut self, message: String, cx: &mut Context<Self>) {
        self.review.busy = false;
        self.review.message = Some(message);
        cx.notify();
    }

    pub(crate) fn finish_hunk(&mut self, cx: &mut Context<Self>) {
        self.review.busy = false;
        self.review.revision = None;
        self.review.message = None;
        self.load(cx);
        cx.notify();
    }

    pub(crate) fn notes_transferred(&mut self, cx: &mut Context<Self>) {
        self.review.notes.clear();
        self.review.composer = None;
        cx.notify();
    }

    fn can_edit(&self) -> bool {
        !self.is_commit() && !self.path.is_empty()
            && !self.patch_text.lines().nth(1).is_some_and(|line| line == "+++ /dev/null" && !self.staged)
            && self.error.is_none()
    }

    fn edit_at(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_edit() { return; }
        if let Some(editor) = self.editor() {
            editor.update(cx, |editor, cx| {
                editor.go_to_line(line, cx);
                editor.focus(window, cx);
            });
        } else {
            cx.emit(DiffPaneEvent::Edit(line));
        }
    }

    fn apply_hunk(&mut self, index: usize, action: HunkAction, revision: &str, cx: &mut Context<Self>) {
        if self.review.busy || self.review.revision.as_deref() != Some(revision) || self.review.hunks.get(index).is_none() {
            return;
        }
        if action == HunkAction::Revert && self.review.confirm != Some(index) {
            self.review.confirm = Some(index);
            cx.notify();
            return;
        }
        self.review.confirm = None;
        self.review.busy = true;
        self.review.message = None;
        cx.emit(DiffPaneEvent::Hunk(GitAction::Hunk {
            path: self.path.clone(), revision: revision.into(), index, action,
        }));
        cx.notify();
    }

    fn begin_note(&mut self, range: &DiffLineRange, window: &mut Window, cx: &mut Context<Self>) {
        if self.review.composer.is_some() { self.save_note(cx); }
        let Some(state) = &self.state else { return; };
        let position = DiffLinePosition::new(range.path().clone(), range.side(), range.start());
        let side = |side| if side == DiffSide::Original { "-" } else { "+" };
        let location = format!("{}  {}{}–{}{}", range.path(), side(range.side()), range.start(), side(range.end_side()), range.end());
        let excerpt = state.read(cx).files().iter()
            .find(|file| file.path() == range.path())
            .and_then(|file| file.source_lines().find(|(p,_)| p == &position))
            .map(|(_,line)| line.chars().take(220).collect()).unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("写下审查意见，按 Enter 添加")));
        let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_note(cx);
                this.focus(window, cx);
            }
        });
        input.read(cx).focus_handle(cx).focus(window, cx);
        self.review.composer = Some(Composer {
            note: Note { position, location, excerpt, text: String::new() }, input, _sub: sub,
        });
        cx.emit(DiffPaneEvent::Pin);
        cx.notify();
    }

    fn save_note(&mut self, cx: &mut Context<Self>) {
        if let Some(mut composer) = self.review.composer.take() {
            composer.note.text = composer.input.read(cx).value().trim().to_string();
            if !composer.note.text.is_empty() {
                self.review.notes.push(composer.note);
            }
        }
        cx.notify();
    }

    fn send_review(&mut self, cx: &mut Context<Self>) {
        self.save_note(cx);
        let scope = if let Some(commit) = &self.commit {
            commit.clone()
        } else if let Some(left) = &self.comparison_left {
            format!("{left} → {}", self.path)
        } else {
            let side = if self.staged { tr("已暂存") } else { tr("未暂存") };
            format!("{} ({side})", self.path)
        };
        let mut text = tr_args("请审查 {scope} 的改动，指出具体位置、风险和建议。", &[("scope", scope)]);
        for note in &self.review.notes {
            text.push_str(&format!("\n\n- {}\n  > {}\n  {}", note.location, note.excerpt, note.text));
        }
        cx.emit(DiffPaneEvent::Draft(text));
    }

    pub(super) fn review_tools(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let editing = self.editor().is_some();
        let count = self.review.notes.len();
        let agent = if count == 0 { tr("审查") } else { format!("{} · {count}", tr("审查")) };
        h_flex().gap_1()
            .when(self.can_edit() || editing, |tools| tools.child(
                Button::new("diff-edit").ghost().xsmall().icon(IconName::Pencil)
                    .label(if editing { tr("完成") } else { tr("编辑") }).selected(editing)
                    .tooltip(tr("在此处编辑工作区文件"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.editor().is_some() { this.leave_editor(window, cx); }
                        else {
                            let line = this.review.hunks.first().map_or(1, |h| h.target);
                            this.edit_at(line, window, cx);
                        }
                    }))
            ))
            .when(editing, |tools| tools.child(
                Button::new("diff-save").xsmall().primary().label(tr("保存"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(editor) = this.editor() { editor.update(cx, |e,cx| e.save(window,cx,false)); }
                    }))
            ))
            .child(Button::new("diff-wrap").ghost().xsmall().label(tr("换行")).selected(self.review.wrap)
                .on_click(cx.listener(|this, _, _, cx| { this.review.wrap = !this.review.wrap; cx.notify(); })))
            .child(Button::new("diff-review").ghost().xsmall().icon(IconName::Bot).label(agent)
                .tooltip(tr("将审查意见放入 Agent 草稿"))
                .on_click(cx.listener(|this, _, _, cx| this.send_review(cx))))
            .when(self.is_commit() && !self.stash, |tools| {
                [("cherry-pick", tr("拣选")), ("revert", tr("撤销提交"))].into_iter().fold(tools, |tools, (op, label)| {
                    tools.child(Button::new(op).ghost().xsmall().label(label).on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(commit) = &this.commit { cx.emit(DiffPaneEvent::CommitAction { operation: op.into(), hash: commit.clone() }); }
                    })))
                })
            })
    }

    pub(super) fn review_bars(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let bar = || h_flex().flex_shrink_0().px_3().py_1().gap_2().text_xs().items_center();
        if let Some(message) = &self.review.message {
            rows.push(bar().text_color(cx.theme().danger)
                .child(div().flex_1().child(message.clone()))
                .child(Button::new("diff-retry").xsmall().ghost().label(tr("刷新")).on_click(cx.listener(|this, _, _, cx| {
                    this.review.message = None;
                    this.load(cx);
                    cx.notify();
                }))).into_any_element());
        }
        if let Some(composer) = &self.review.composer {
            rows.push(bar().child(Label::new(composer.note.location.clone()).text_xs())
                .child(div().flex_1().min_w_0().child(Input::new(&composer.input).small()))
                .child(Button::new("diff-note-add").primary().xsmall().label(tr("添加意见"))
                    .on_click(cx.listener(|this, _, _, cx| this.save_note(cx))))
                .child(Button::new("diff-note-cancel").ghost().xsmall().label(tr("取消"))
                    .on_click(cx.listener(|this, _, _, cx| { this.review.composer = None; cx.notify(); })))
                .into_any_element());
        }
        if !self.review.notes.is_empty() {
            let mut list = v_flex().id("diff-notes").overflow_y_scroll().max_h(px(110.)).flex_shrink_0();
            for (ix, note) in self.review.notes.iter().enumerate() {
                let position = note.position.clone();
                list = list.child(bar()
                    .child(Button::new(("diff-note-go",ix)).xsmall().ghost().label(note.location.clone())
                        .on_click(cx.listener(move |this,_,_,cx| {
                            if let Some(state) = &this.state {
                                state.update(cx, |s,cx| s.scroll_to_line(position.clone(),cx));
                            }
                        })))
                    .child(div().flex_1().min_w_0().truncate().child(note.text.clone()))
                    .child(Button::new(("diff-note-remove",ix)).xsmall().ghost().icon(IconName::X)
                        .tooltip(tr("移除意见")).on_click(cx.listener(move |this,_,_,cx| {
                            if ix < this.review.notes.len() { this.review.notes.remove(ix); cx.notify(); }
                        }))));
            }
            rows.push(list.into_any_element());
        }
        rows
    }

    fn hunk_controls(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(hunk) = self.review.hunks.get(ix) else { return div().into_any_element(); };
        let Some(revision) = self.review.revision.clone() else { return div().into_any_element(); };
        let action = if self.staged { HunkAction::Unstage } else { HunkAction::Stage };
        let caption = if self.staged { tr("取消暂存此块") } else { tr("暂存此块") };
        let busy = self.review.busy;
        let prompt = self.review.confirm == Some(ix);
        let line = hunk.target;
        let version = revision.clone();
        let mut strip = h_flex().id(("review-hunk", ix)).w_full().h(px(30.)).px_2().gap_2()
            .bg(cx.theme().sidebar).text_xs().items_center()
            .child(div().text_color(cx.theme().muted_foreground).child(format!("+{}  −{}", hunk.added, hunk.removed)))
            .child(Button::new(("hunk-stage", ix)).xsmall().ghost().disabled(busy).label(caption)
                .on_click(cx.listener(move |this,_,_,cx|this.apply_hunk(ix,action,&version,cx))));
        if !self.staged && !self.patch_text.starts_with("--- /dev/null\n") {
            let button = Button::new(("hunk-revert", ix)).xsmall().disabled(busy)
                .on_click(cx.listener(move |this,_,_,cx|this.apply_hunk(ix,HunkAction::Revert,&revision,cx)));
            strip = if prompt {
                strip.child(button.danger().label(tr("确认还原此块")))
                    .child(Button::new(("hunk-cancel",ix)).xsmall().ghost().label(tr("取消")).on_click(cx.listener(|this,_,_,cx| {
                        this.review.confirm = None; cx.notify();
                    })))
            } else {
                strip.child(button.ghost().icon(IconName::Undo2).label(tr("还原此块")))
            };
        }
        if self.can_edit() {
            strip = strip.child(Button::new(("hunk-edit", ix)).ghost().xsmall().icon(IconName::Pencil).tooltip(tr("编辑此处"))
                .on_click(cx.listener(move |this,_,window,cx|this.edit_at(line,window,cx))));
        }
        strip.into_any_element()
    }

    pub(super) fn review_diff(&self, state: &Entity<DiffState>, cx: &mut Context<Self>) -> Diff {
        let weak = cx.entity().downgrade();
        let edit = weak.clone();
        let add = weak.clone();
        let annotations = self.review.hunks.iter().enumerate()
            .filter(|_| self.review.revision.is_some())
            .map(|(index,hunk)| DiffAnnotation::line(index, hunk.anchor.clone()));
        Diff::new(state).soft_wrap(self.review.wrap)
            .annotations(annotations)
            .render_annotation(move |annotation, _, cx| {
                let ElementId::Integer(ix) = annotation.id() else { return div().into_any_element(); };
                weak.update(cx, |pane,cx|pane.hunk_controls(*ix as usize,cx)).unwrap_or_else(|_|div().into_any_element())
            })
            .on_add_annotation(move |range,window,cx| {
                let _ = add.update(cx, |this,cx|this.begin_note(range,window,cx));
            })
            .on_line_click(move |position,event,window,cx| {
                if event.click_count() == 2 && position.side() == DiffSide::Modified {
                    let _ = edit.update(cx, |this,cx|this.edit_at(position.line(),window,cx));
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_and_targets_follow_the_host_hunks() {
        let view = "--- a/x\n+++ b/x\n@@ -1,3 +1,4 @@\n context\n-old\n+new\n+more\n end\n@@ -22,2 +23,1 @@\n-old\n next\n";
        let rows = index_hunks(view, &"x".into());
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].added, rows[0].removed, rows[0].target), (2,1,2));
        assert_eq!(rows[0].anchor, DiffLinePosition::new("x", DiffSide::Modified, 3));
        assert_eq!(rows[1].anchor, DiffLinePosition::new("x", DiffSide::Original, 22));
        assert_eq!(rows[1].target, 23);
    }
}
