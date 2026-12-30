use super::DeckApp;
use crate::backend::RepoCommand;
use crate::diff_pane::{DiffPane, DiffPaneEvent};
use crate::i18n::tr;
use cob_server_protocol::GitIntegrationAction;
use gpui_kit::{Context, Entity, Window};

impl DeckApp {
    pub(super) fn on_diff_event(
        &mut self,
        diff: &Entity<DiffPane>,
        event: &DiffPaneEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, DiffPaneEvent::EditorAttached) {
            if let Some(editor) = diff.read(cx).editor().cloned() {
                let sub = Self::editor_subscription(&editor, window, cx);
                diff.update(cx, |pane, _| pane.set_editor_subscription(sub));
            }
            return;
        }
        let Some(space) = self.current_space() else {
            return;
        };
        let Some((id, _)) = space
            .panes
            .iter()
            .find(|(_, pane)| pane.diff() == Some(diff))
        else {
            return;
        };
        let Some(tab) = space.layout.pane_tab(id).map(|tab| tab.id.clone()) else {
            return;
        };
        let ws = self.host.active_ws.clone();
        let path = diff.read(cx).path().to_string();
        let Some(backend) = space.backend.clone() else {
            return;
        };
        match event {
            DiffPaneEvent::EditorAttached => {}
            DiffPaneEvent::Pin => {
                if let Some(space) = self.current_space_mut() {
                    space.clear_preview_tab(&tab);
                }
                self.persist_layouts(cx);
                cx.notify();
            }
            DiffPaneEvent::OpenFile(path) => self.open_file(&ws, path, window, cx),
            DiffPaneEvent::Hunk(action) => {
                if space
                    .panes
                    .values()
                    .filter_map(|pane| pane.editor(cx))
                    .any(|editor| {
                        editor.read(cx).path().as_ref() == path && editor.read(cx).is_dirty()
                    })
                {
                    diff.update(cx, |pane, cx| {
                        pane.fail_review(tr("文件有未保存的编辑，请先保存"), cx)
                    });
                    return;
                }
                let reply = backend.git_run(RepoCommand::Action(action.clone()));
                let generation = self.host_generation;
                let weak = diff.downgrade();
                cx.spawn_in(window, async move |this, cx| {
                    let result = reply.resolve().await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        let _ = weak.update(cx, |pane, cx| match result {
                            Ok(()) => pane.finish_hunk(cx),
                            Err(err) => pane.fail_review(err.to_string(), cx),
                        });
                        if this.host_generation == generation && this.host.active_ws == ws {
                            this.refresh_git(cx);
                            this.check_open_editors(window, cx);
                        }
                    });
                })
                .detach();
            }
            DiffPaneEvent::CommitAction { operation, hash } => {
                self.confirm_repo_command(
                    RepoCommand::Integrate {
                        operation: operation.clone(),
                        action: GitIntegrationAction::Start,
                        target: Some(hash.clone()),
                    },
                    window,
                    cx,
                );
            }
        }
    }
}
