use super::*;
use crate::backend::RepoCommand;
use cob_server_protocol::GitIntegrationAction;

impl DeckApp {
    pub(super) fn on_diff_event(
        &mut self,
        diff: &Entity<DiffPane>,
        event: &DiffPaneEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(space) = self.current_space() else { return; };
        let Some((id,_)) = space.panes.iter().find(|(_,pane)| pane.diff() == Some(diff)) else { return; };
        let Some(tab) = space.layout.pane_tab(id).map(|tab|tab.id.clone()) else { return; };
        let ws = self.active_ws.clone();
        let path = diff.read(cx).path().to_string();
        let Some(backend) = space.backend.clone() else { return; };
        if matches!(event, DiffPaneEvent::Pin | DiffPaneEvent::Edit(_) | DiffPaneEvent::Draft(_)) {
            if let Some(space) = self.current_space_mut() { space.clear_preview_tab(&tab); }
            self.persist_layouts(cx);
        }
        match event {
            DiffPaneEvent::Pin => cx.notify(),
            DiffPaneEvent::OpenFile(path) => self.open_file(&ws,path,window,cx),
            DiffPaneEvent::Edit(line) => {
                let line = *line;
                if self.has_dirty_path(&path, cx) {
                    self.open_file_at(&ws, &path, Some(line), window, cx);
                    return;
                }
                let generation = self.host_generation;
                let weak = diff.downgrade();
                cx.spawn_in(window, async move |this, cx| {
                    let result = backend.read_file(&path).resolve().await;
                    let _ = this.update_in(cx, |this,window,cx| {
                        let Some(diff) = weak.upgrade() else { return; };
                        if this.host_generation != generation || this.active_ws != ws
                            || this.current_space().is_none_or(|space| !space.panes.values().any(|item| item.diff() == Some(&diff)))
                            || diff.read(cx).editor().is_some() {
                            return;
                        }
                        if this.has_dirty_path(&path, cx) {
                            diff.update(cx, |pane,cx|pane.fail_review(tr("文件有未保存的编辑，请先保存"),cx));
                            return;
                        }
                        let content = match result {
                            Ok(content) if !content.binary && !content.truncated => content,
                            Ok(_) => {
                                diff.update(cx, |pane,cx| pane.fail_review(tr("二进制文件或截断的文件无法编辑"),cx));
                                return;
                            }
                            Err(e) => {
                                diff.update(cx, |pane,cx|pane.fail_review(e.to_string(),cx));
                                return;
                            }
                        };
                        let editor = cx.new(|cx| {
                            let mut editor = EditorPane::new(window,cx,&content,backend);
                            editor.go_to_line(line,cx);
                            editor
                        });
                        let sub = Self::editor_subscription(&editor,window,cx);
                        if this.current_space().and_then(Space::active_pane).and_then(PaneItem::diff) == Some(&diff) {
                            editor.update(cx, |editor,cx| editor.focus(window,cx));
                        }
                        diff.update(cx, |pane,cx|pane.set_editor(editor,sub,cx));
                        cx.notify();
                    });
                }).detach();
            }
            DiffPaneEvent::Hunk(action) => {
                if self.has_dirty_path(&path,cx) {
                    diff.update(cx,|pane,cx|pane.fail_review(tr("文件有未保存的编辑，请先保存"),cx));
                    return;
                }
                let reply = backend.git_run(RepoCommand::Action(action.clone()));
                let generation = self.host_generation;
                let weak = diff.downgrade();
                cx.spawn_in(window,async move |this,cx| {
                    let result = reply.resolve().await;
                    let _ = this.update_in(cx,|this,window,cx| {
                        let _ = weak.update(cx,|pane,cx|match result {
                            Ok(()) => pane.finish_hunk(cx),
                            Err(err) => pane.fail_review(err.to_string(),cx),
                        });
                        if this.host_generation == generation && this.active_ws == ws {
                            this.refresh_git(cx);
                            this.check_open_editors(window,cx);
                        }
                    });
                }).detach();
            }
            DiffPaneEvent::Draft(text) => {
                if let Some(chat) = self.chat_for_review(window,cx) {
                    chat.update(cx, |chat,cx| {
                        chat.append_draft(text,window,cx);
                        chat.focus(window,cx);
                    });
                    diff.update(cx, |pane,cx|pane.notes_transferred(cx));
                }
            }
            DiffPaneEvent::CommitAction { operation, hash } => {
                self.confirm_repo_command(RepoCommand::Integrate {
                    operation: operation.clone(), action: GitIntegrationAction::Start, target: Some(hash.clone())
                },window,cx);
            }
        }
    }

    fn has_dirty_path(&self, path:&str, cx:&App) -> bool {
        self.current_space().is_some_and(|space| space.panes.values().filter_map(|p|p.editor(cx))
            .any(|editor|editor.read(cx).path().as_ref() == path && editor.read(cx).is_dirty()))
    }

    fn chat_for_review(&mut self, window:&mut Window, cx:&mut Context<Self>) -> Option<Entity<ChatPane>> {
        let space = self.current_space()?;
        // Prefer the chat visible alongside this diff, then a recently opened chat.
        let target = space.active_tab().into_iter().chain(space.layout.tabs.iter().rev()).find_map(|tab| {
            tab.leaves().into_iter().find_map(|id| {
                let chat = space.panes.get(id)?.chat()?;
                chat.read(cx).accepts_review().then(|| (tab.id.clone(),id.to_string(),chat.clone()))
            })
        });
        if let Some((tab,pane,chat)) = target {
            self.activate_pane(&tab,&pane,window,cx);
            Some(chat)
        } else {
            self.new_chat(None,window,cx)
        }
    }
}
